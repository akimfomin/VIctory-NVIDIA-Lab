use super::*;

struct Recording {
    _allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList4,
}

impl Recording {
    fn new(device: &ID3D12Device5, kind: D3D12_COMMAND_LIST_TYPE) -> Result<Self> {
        // SAFETY: the allocator and open list use the same device and kind.
        unsafe {
            let allocator = device.CreateCommandAllocator(kind)?;
            let list = device.CreateCommandList(0, kind, &allocator, None)?;
            Ok(Self { _allocator: allocator, list })
        }
    }

    fn close(&self) -> Result<ID3D12CommandList> {
        // SAFETY: callers close each recording exactly once before submission.
        unsafe { self.list.Close()?; }
        Ok(self.list.cast()?)
    }
}

fn ray_arguments(device: &ID3D12Device5, root: &ID3D12RootSignature, scene_count: usize) -> Result<ID3D12CommandSignature> {
    let mut arguments = [0, 2, 3][..scene_count].iter().map(|&param| D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                ShaderResourceView: D3D12_INDIRECT_ARGUMENT_DESC_0_3 { RootParameterIndex: param },
            },
    }).collect::<Vec<_>>();
    arguments.push(D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, ..Default::default() });
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: (8 * scene_count + 16) as u32,
        NumArgumentDescs: arguments.len() as u32,
        pArgumentDescs: arguments.as_ptr(),
        NodeMask: 0,
    };
    let mut signature = None;
    // SAFETY: the descriptor slices remain live through the call. The root
    // scene SRVs are followed by three group counts and trailing padding.
    unsafe { device.CreateCommandSignature(&desc, root, &mut signature)?; }
    signature.ok_or_else(|| "No indirect command signature".into())
}

fn write_arguments(resource: &ID3D12Resource, scenes: &[&ID3D12Resource], groups: u32) -> Result<()> {
    let mut args = Vec::with_capacity(2 * scenes.len() + 4);
    for scene in scenes {
        let gpu = address(scene);
        args.extend([gpu as u32, (gpu >> 32) as u32]);
    }
    args.extend([groups, 1, 1, 0]);
    let mut mapped = null_mut();
    let empty = D3D12_RANGE { Begin: 0, End: 0 };
    let bytes = size_of_val(args.as_slice());
    let written = D3D12_RANGE { Begin: 0, End: bytes };
    // SAFETY: the caller allocated a fresh upload buffer of the exact
    // stride. The GPU will not read it until submission after this write.
    unsafe {
        resource.Map(0, Some(&empty), Some(&mut mapped))?;
        copy_nonoverlapping(args.as_ptr().cast::<u8>(), mapped.cast::<u8>(), bytes);
        resource.Unmap(0, Some(&written));
    }
    Ok(())
}

/// The fixtures that use a selector include a second geometry and a second
/// primitive in the far BLAS to check the nonzero metadata ABI.
fn reference_answer(input: Probe, near_x: f32, distinct_indices: bool, scene: usize) -> Answer {
    let mut answer = software(input, near_x);
    if distinct_indices && answer[1] == 22 {
        answer[1] += scene as u32 * 2;
        answer[2] = 1;
        answer[3] = 1;
    }
    answer
}

pub(super) fn run(root_path: &Path, shader_path: &Path, stale_generation: bool, indirect: bool) -> Result<()> {
    let mut device: Option<ID3D12Device5> = None;
    // SAFETY: the COM out parameter matches the requested device type.
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device)?; }
    let device = device.ok_or("No D3D12 device")?;
    let root_blob = std::fs::read(root_path)?;
    // SAFETY: the serialized signature bytes remain live through creation.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &root_blob)? };
    let pipeline = compute_pipeline(&device, &root, &std::fs::read(shader_path)?)?;
    let fallback_path = std::env::var_os("VICTORY_RT_CHECK_FALLBACK_SHADER").map(std::path::PathBuf::from);
    let fallback = fallback_path.as_ref()
        .map(|path| compute_pipeline(&device, &root, &std::fs::read(path)?)).transpose()?;
    let select = fallback.is_some();
    if select && !indirect {
        return Err("The three-scene fixture requires the indirect path".into());
    }
    let scene_count = if select { 3 } else { 1 };
    let swap_tables = select && std::env::var_os("VICTORY_RT_CHECK_SWAP_TLAS").is_some_and(|value| value == "1");
    let signature = indirect.then(|| ray_arguments(&device, &root, scene_count)).transpose()?;
    let direct = D3D12_COMMAND_LIST_TYPE_DIRECT;
    let compute = D3D12_COMMAND_LIST_TYPE_COMPUTE;
    // SAFETY: these queues and fences use supported settings on the same device.
    let (producer, consumer, produced, consumed): (ID3D12CommandQueue, ID3D12CommandQueue, ID3D12Fence, ID3D12Fence) = unsafe {
        let queue = |kind| device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() });
        (queue(direct)?, queue(compute)?, device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
         device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?)
    };

    let vertices = upload(&device, &VERTICES)?;
    let shifted = upload(&device, &VERTICES.map(|[x, y, z]| [x + 2.0, y, z]))?;
    let triangles = |resource| native_blas::triangles(address(resource), VERTICES.len() as u32,
        None, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE).ok_or("Invalid triangle data");
    let setup = Recording::new(&device, direct)?;
    let bottoms = refit_triangle(&device, &setup.list, [triangles(&vertices)?, triangles(&shifted)?])?;
    uav_barrier(&setup.list);
    let far = if select {
        let outside = VERTICES.map(|[x, y, z]| [x + 32.0, y, z]);
        let far_vertices = upload(&device, &[outside, VERTICES].concat())?;
        let second = native_blas::triangles(address(&far_vertices), 6, None, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)
            .ok_or("Invalid triangle data")?;
        // SAFETY: both geometries use the live upload. The first descriptor
        // holds only the offscreen primitive and the second holds both.
        let bottom = unsafe { native_blas::BottomLevel::record(&device, &setup.list, &[triangles(&far_vertices)?, second], None)? };
        uav_barrier(&setup.list);
        Some((bottom, far_vertices))
    } else {
        None
    };
    let predicates = if let Some(path) = &fallback_path {
        let gate_root = std::fs::read(path.with_file_name("scene-gate-root.bin"))?;
        // SAFETY: the compiled signature bytes live through creation.
        let gate_root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &gate_root)? };
        let gate = compute_pipeline(&device, &gate_root, &std::fs::read(path.with_file_name("scene-gate.dxil"))?)?;
        let mut proofs = Vec::with_capacity(9);
        for generation in 1..=3 {
            proofs.extend([
                // An irrelevant excluded bit still leaves the query covered.
                [generation, generation, 0xda, 0xda],
                [if generation == 2 && !stale_generation { 0 } else { generation }, generation, 0xff, 0xda],
                [generation, generation, 0xff, 0xff],
            ]);
        }
        let status = upload(&device, &proofs)?;
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let predicate = buffer(&device, 24, D3D12_HEAP_TYPE_DEFAULT, uav)?;
        // SAFETY: nine proof records and three predicate words are valid
        // throughout the producer and consumer fences.
        unsafe {
            setup.list.SetComputeRootSignature(&gate_root);
            setup.list.SetPipelineState(&gate);
            setup.list.SetComputeRootShaderResourceView(0, address(&status));
            setup.list.SetComputeRootUnorderedAccessView(1, address(&predicate));
            setup.list.Dispatch(3, 1, 1);
            transition(&setup.list, &predicate, uav, D3D12_RESOURCE_STATE_PREDICATION);
        }
        Some((predicate, status, gate_root, gate))
    } else {
        None
    };
    let setup_list = setup.close()?;

    let inputs = probes();
    assert_eq!(inputs.len(), 15, "the shader has fifteen ray inputs per scene");
    let ray_count = inputs.len() * scene_count;
    let probes = upload(&device, &inputs)?;
    let answer_bytes = (size_of::<Answer>() * ray_count) as u64;
    let offsets = [0.0, 2.0, 0.0];
    let total_bytes = answer_bytes * offsets.len() as u64;
    let readback = buffer(&device, total_bytes, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?;
    let visit_bytes = (ray_count * size_of::<u32>()) as u64;
    let route_zero = select.then(|| upload(&device, &vec![0u32; ray_count])).transpose()?;
    let route_readback = select.then(|| buffer(
        &device, visit_bytes * offsets.len() as u64, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST,
    )).transpose()?;
    let mut generations = Vec::with_capacity(offsets.len());
    let mut dispatches = Vec::with_capacity(offsets.len());
    for near_blas in [&bottoms.original, &bottoms.updated, &bottoms.original] {
        let mut near = instance(near_blas, 11, 1, 0.0, 2.0);
        near._bitfield2 = (D3D12_RAYTRACING_INSTANCE_FLAG_FORCE_NON_OPAQUE.0 as u32) << 24;
        let far_structure = far.as_ref().map_or(&bottoms.original, |(bottom, _)| &bottom.structure);
        let build = Recording::new(&device, direct)?;
        let mut scenes = Vec::with_capacity(scene_count);
        for slot in 0..scene_count {
            let instances = upload(&device, &[near, instance(far_structure, 22 + slot as u32 * 2, 2, 0.0, 4.0)])?;
            // SAFETY: every upload and BLAS survives both queues' work.
            let scene = unsafe { native_tlas::TopLevel::record(&device, &build.list, address(&instances), 2, 0)? };
            scenes.push((instances, scene));
        }
        uav_barrier(&build.list);
        let commands = build.close()?;
        generations.push((scenes, build, commands));
    }

    for i in 0..generations.len() {
        let generation = if (stale_generation || select) && i == 1 { 0 } else { i };
        let scenes = &generations[generation].0;
        let trace = Recording::new(&device, compute)?;
        let list = &trace.list;
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let result = buffer(&device, answer_bytes, D3D12_HEAP_TYPE_DEFAULT, uav)?;
        let args = indirect.then(|| upload(&device, &vec![0u32; 2 * scene_count + 4])).transpose()?;
        let visits = select.then(|| buffer(&device, visit_bytes, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COPY_DEST)).transpose()?;
        let fallback_input = select.then(|| {
            let expected: Vec<_> = (0..scene_count).flat_map(|slot|
                inputs.iter().map(move |&input| reference_answer(input, offsets[i], select, slot))).collect();
            upload(&device, &expected)
        }).transpose()?;
        // SAFETY: the queue wait orders the selected scene's build. Root
        // views remain live and each copy writes a separate readback slice.
        unsafe {
            list.SetPipelineState(&pipeline);
            list.SetComputeRootSignature(&root);
            list.SetComputeRootShaderResourceView(1, address(&probes));
            list.SetComputeRootUnorderedAccessView(if select { 4 } else { 2 }, address(&result));
            let predicate = predicates.as_ref().map(|(buffer, _, _, _)| buffer);
            if let Some((predicate, visits)) = predicate.zip(visits.as_ref()) {
                let zero = route_zero.as_ref().ok_or("No route initialization buffer")?;
                list.CopyBufferRegion(visits, 0, zero, 0, visit_bytes);
                transition(list, visits, D3D12_RESOURCE_STATE_COPY_DEST, uav);
                list.SetComputeRootUnorderedAccessView(5, address(visits));
                list.SetPredication(predicate, i as u64 * 8, D3D12_PREDICATION_OP_EQUAL_ZERO);
            }
            if let Some((signature, args)) = signature.as_ref().zip(args.as_ref()) {
                list.ExecuteIndirect(signature, 1, args, 0, None, 0);
            } else {
                list.SetComputeRootShaderResourceView(0, address(&scenes[0].1.structure));
                list.Dispatch(ray_count as u32, 1, 1);
            }
            if let Some((predicate, fallback)) = predicate.zip(fallback.as_ref()) {
                let visits = visits.as_ref().ok_or("No route output")?;
                let input = fallback_input.as_ref().ok_or("No reference results")?;
                let route_readback = route_readback.as_ref().ok_or("No route readback")?;
                uav_barrier(list);
                list.SetPredication(predicate, i as u64 * 8, D3D12_PREDICATION_OP_NOT_EQUAL_ZERO);
                list.SetPipelineState(fallback);
                list.SetComputeRootShaderResourceView(1, address(input));
                list.Dispatch(ray_count as u32, 1, 1);
                list.SetPredication(None, 0, D3D12_PREDICATION_OP_EQUAL_ZERO);
                transition(list, visits, uav, D3D12_RESOURCE_STATE_COPY_SOURCE);
                list.CopyBufferRegion(route_readback, i as u64 * visit_bytes, visits, 0, visit_bytes);
            }
            transition(list, &result, uav, D3D12_RESOURCE_STATE_COPY_SOURCE);
            list.CopyBufferRegion(&readback, i as u64 * answer_bytes, &result, 0, answer_bytes);
        }
        let commands = trace.close()?;
        dispatches.push((result, trace, commands, args, generation, visits, fallback_input));
    }
    for (_, _, _, args, generation, _, _) in &dispatches {
        if let Some(args) = args {
            let mut scenes = generations[*generation].0.iter().map(|(_, scene)| &scene.structure).collect::<Vec<_>>();
            if swap_tables {
                scenes.swap(1, 2);
            }
            write_arguments(args, &scenes, ray_count as u32)?;
        }
    }

    // SAFETY: all command lists have closed and match their queue types.
    // Each build signals before its matching dispatch. The producer cannot
    // pass a consumer fence until the corresponding dispatch has finished.
    // Both generations and all command allocators survive the final wait.
    unsafe {
        producer.ExecuteCommandLists(&[Some(setup_list)]);
        for (i, (build, trace)) in generations.iter().zip(&dispatches).enumerate() {
            let value = i as u64 + 1;
            producer.ExecuteCommandLists(&[Some(build.2.clone())]);
            producer.Signal(&produced, value)?;
            consumer.Wait(&produced, value)?;
            consumer.ExecuteCommandLists(&[Some(trace.2.clone())]);
            consumer.Signal(&consumed, value)?;
            if i + 1 < generations.len() {
                producer.Wait(&consumed, value)?;
            }
        }
    }
    wait_fence(&consumed, offsets.len() as u64)?;
    let mut mapped = null_mut();
    let range = D3D12_RANGE { Begin: 0, End: total_bytes as usize };
    // SAFETY: the consumer fence completed, the mapped buffer contains all
    // result slices, and the typed view is copied before Unmap.
    let answers = unsafe {
        readback.Map(0, Some(&range), Some(&mut mapped))?;
        let data = std::slice::from_raw_parts(mapped.cast::<Answer>(), offsets.len() * ray_count).to_vec();
        readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        data
    };
    let expected = offsets.iter().flat_map(|&x| (0..scene_count).flat_map(move |slot|
        inputs.into_iter().map(move |input| reference_answer(input, x, select, slot))));
    let mismatches = answers.iter().zip(expected).filter(|(actual, expected)| **actual != *expected).count();
    if mismatches != 0 {
        return Err(format!("{mismatches} GPU results differed in queue order").into());
    }
    if let Some(visits) = &route_readback {
        let bytes = visit_bytes as usize * offsets.len();
        let range = D3D12_RANGE { Begin: 0, End: bytes };
        // SAFETY: we have waited for all copies into this readback buffer.
        let expected_counts = unsafe {
            visits.Map(0, Some(&range), Some(&mut mapped))?;
            let counts = std::slice::from_raw_parts(mapped.cast::<u32>(), ray_count * offsets.len());
            let expected = counts.chunks_exact(ray_count).zip([1, 2, 1])
                .all(|(batch, expected)| batch.iter().all(|&actual| actual == expected));
            visits.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            expected
        };
        if !expected_counts {
            return Err("Expected exactly one GPU path per ray, native then fallback then native".into());
        }
        println!("GPU path markers: native / fallback / native");
    }
    let path = if indirect { "late-bound indirect" } else { "direct" };
    println!("{} exact GPU results across {scene_count} scene inputs and three fenced generations on two queues ({path})", answers.len());
    Ok(())
}


/// Replay one closed consumer after queue-ordered predicate updates. The
/// command list and its outputs are retained and each earlier use is fenced.
pub(super) fn replay_gate() -> Result<()> {
    let mut device: Option<ID3D12Device5> = None;
    // SAFETY: the out parameter matches the requested D3D12 interface.
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device)?; }
    let device = device.ok_or("No D3D12 device")?;
    let direct = D3D12_COMMAND_LIST_TYPE_DIRECT;
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
    // SAFETY: the versioned feature query writes exactly this structure.
    unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS3, (&raw mut options).cast(),
            size_of_val(&options) as u32)?;
    }
    if options.WriteBufferImmediateSupportFlags.0 & D3D12_COMMAND_LIST_SUPPORT_FLAG_DIRECT.0 == 0 {
        return Err("Direct queue WriteBufferImmediate unavailable".into());
    }
    // SAFETY: the queue descriptor and initially empty fence share the device.
    let (queue, fence): (ID3D12CommandQueue, ID3D12Fence) = unsafe {
        (device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: direct, ..Default::default() })?,
         device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?)
    };
    let common = D3D12_RESOURCE_STATE_COMMON;
    let predicated = D3D12_RESOURCE_STATE_PREDICATION;
    let dst = D3D12_RESOURCE_STATE_COPY_DEST;
    let src = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let predicate = buffer(&device, 8, D3D12_HEAP_TYPE_DEFAULT, common)?;
    let routes = buffer(&device, 8, D3D12_HEAP_TYPE_DEFAULT, common)?;
    let markers = upload(&device, &[0u32, 0, 1, 2])?;
    let result = buffer(&device, 24, D3D12_HEAP_TYPE_READBACK, dst)?;
    let consumer = Recording::new(&device, direct)?;
    let list = &consumer.list;
    // SAFETY: the prelude sets the predicate state. All views and
    // resources named by this unchanged list remain live until the fence.
    unsafe {
        transition(list, &routes, common, dst);
        list.CopyBufferRegion(&routes, 0, &markers, 0, 8);
        list.SetPredication(&predicate, 0, D3D12_PREDICATION_OP_EQUAL_ZERO);
        list.CopyBufferRegion(&routes, 0, &markers, 8, 4);
        list.SetPredication(&predicate, 0, D3D12_PREDICATION_OP_NOT_EQUAL_ZERO);
        list.CopyBufferRegion(&routes, 4, &markers, 12, 4);
        list.SetPredication(None, 0, D3D12_PREDICATION_OP_EQUAL_ZERO);
        transition(list, &predicate, predicated, common);
        transition(list, &routes, dst, src);
    }
    let commands = consumer.close()?;
    for (i, eligible) in [1, 0, 1].into_iter().enumerate() {
        let prelude = Recording::new(&device, direct)?;
        let copy = Recording::new(&device, direct)?;
        // SAFETY: previous execution has finished, and the predicate is
        // back in common. Only the queue writes the proof for this replay.
        unsafe {
            transition(&prelude.list, &predicate, common, dst);
            let writes = [
                D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: address(&predicate), Value: eligible },
                D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: address(&predicate) + 4, Value: 0 },
            ];
            prelude.list.WriteBufferImmediate(writes.len() as u32, writes.as_ptr(), None);
            transition(&prelude.list, &predicate, dst, predicated);
            copy.list.CopyBufferRegion(&result, i as u64 * 8, &routes, 0, 8);
            transition(&copy.list, &routes, src, common);
            queue.ExecuteCommandLists(&[Some(prelude.close()?), Some(commands.clone()), Some(copy.close()?)]);
            queue.Signal(&fence, i as u64 + 1)?;
        }
        wait_fence(&fence, i as u64 + 1)?;
    }
    let mut mapped = null_mut();
    let read = D3D12_RANGE { Begin: 0, End: 24 };
    let empty = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: all queue writes are complete and six words fit in the readback.
    unsafe {
        result.Map(0, Some(&read), Some(&mut mapped))?;
        let actual = mapped.cast::<[u32; 6]>().read_unaligned();
        result.Unmap(0, Some(&empty));
        if actual != [1, 0, 0, 2, 1, 0] {
            return Err(format!("Wrong replay path markers: {actual:?}").into());
        }
    }
    println!("Same closed list replayed three times; GPU markers native / fallback / native");
    Ok(())
}
