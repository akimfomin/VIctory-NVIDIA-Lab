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

const ARGUMENT_WORDS: usize = 6;

fn ray_arguments(device: &ID3D12Device5, root: &ID3D12RootSignature) -> Result<ID3D12CommandSignature> {
    let arguments = [
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                ShaderResourceView: D3D12_INDIRECT_ARGUMENT_DESC_0_3 { RootParameterIndex: 0 },
            },
        },
        D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, ..Default::default() },
    ];
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: (ARGUMENT_WORDS * size_of::<u32>()) as u32,
        NumArgumentDescs: arguments.len() as u32,
        pArgumentDescs: arguments.as_ptr(),
        NodeMask: 0,
    };
    let mut signature = None;
    // SAFETY: the descriptor slices remain live through the call. Root
    // parameter 0 is the ray scene's root SRV, followed by three group counts.
    unsafe { device.CreateCommandSignature(&desc, root, &mut signature)?; }
    signature.ok_or_else(|| "No indirect command signature".into())
}

fn write_arguments(resource: &ID3D12Resource, scene: &ID3D12Resource, groups: u32) -> Result<()> {
    let gpu = address(scene);
    let args = [gpu as u32, (gpu >> 32) as u32, groups, 1, 1, 0];
    let mut mapped = null_mut();
    let empty = D3D12_RANGE { Begin: 0, End: 0 };
    let bytes = size_of_val(&args);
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

pub(super) fn run(root_path: &Path, shader_path: &Path, stale_generation: bool, indirect: bool) -> Result<()> {
    let mut device: Option<ID3D12Device5> = None;
    // SAFETY: the COM out parameter matches the requested device type.
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device)?; }
    let device = device.ok_or("No D3D12 device")?;
    let root_blob = std::fs::read(root_path)?;
    // SAFETY: the serialized signature bytes remain live through creation.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &root_blob)? };
    let pipeline = compute_pipeline(&device, &root, &std::fs::read(shader_path)?)?;
    let signature = indirect.then(|| ray_arguments(&device, &root)).transpose()?;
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
    let setup_list = setup.close()?;

    let inputs = probes();
    let probes = upload(&device, &inputs)?;
    let answer_bytes = (size_of::<Answer>() * inputs.len()) as u64;
    let offsets = [0.0, 2.0, 0.0];
    let total_bytes = answer_bytes * offsets.len() as u64;
    let readback = buffer(&device, total_bytes, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?;
    let mut generations = Vec::with_capacity(offsets.len());
    let mut dispatches = Vec::with_capacity(offsets.len());
    for near_blas in [&bottoms.original, &bottoms.updated, &bottoms.original] {
        let mut near = instance(near_blas, 11, 1, 0.0, 2.0);
        near._bitfield2 = (D3D12_RAYTRACING_INSTANCE_FLAG_FORCE_NON_OPAQUE.0 as u32) << 24;
        let instances = upload(&device, &[near, instance(&bottoms.original, 22, 2, 0.0, 4.0)])?;
        let build = Recording::new(&device, direct)?;
        // SAFETY: the upload and both BLAS are retained, and the direct queue
        // completes setup before this list can build from them.
        let scene = unsafe { native_tlas::TopLevel::record(&device, &build.list, address(&instances), 2, 0)? };
        uav_barrier(&build.list);
        let commands = build.close()?;
        generations.push((instances, build, scene, commands));
    }

    for i in 0..generations.len() {
        let generation = if stale_generation && i == 1 { 0 } else { i };
        let scene = &generations[generation].2;
        let trace = Recording::new(&device, compute)?;
        let list = &trace.list;
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let result = buffer(&device, answer_bytes, D3D12_HEAP_TYPE_DEFAULT, uav)?;
        let args = indirect.then(|| upload(&device, &[0u32; ARGUMENT_WORDS])).transpose()?;
        // SAFETY: the queue wait orders the selected scene's build. Root
        // views remain live and each copy writes a separate readback slice.
        unsafe {
            list.SetPipelineState(&pipeline);
            list.SetComputeRootSignature(&root);
            list.SetComputeRootShaderResourceView(1, address(&probes));
            list.SetComputeRootUnorderedAccessView(2, address(&result));
            if let Some((signature, args)) = signature.as_ref().zip(args.as_ref()) {
                list.ExecuteIndirect(signature, 1, args, 0, None, 0);
            } else {
                list.SetComputeRootShaderResourceView(0, address(&scene.structure));
                list.Dispatch(inputs.len() as u32, 1, 1);
            }
            transition(list, &result, uav, D3D12_RESOURCE_STATE_COPY_SOURCE);
            list.CopyBufferRegion(&readback, i as u64 * answer_bytes, &result, 0, answer_bytes);
        }
        let commands = trace.close()?;
        dispatches.push((result, trace, commands, args, generation));
    }
    for (_, _, _, args, generation) in &dispatches {
        if let Some(args) = args {
            write_arguments(args, &generations[*generation].2.structure, inputs.len() as u32)?;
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
            producer.ExecuteCommandLists(&[Some(build.3.clone())]);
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
        let data = std::slice::from_raw_parts(mapped.cast::<Answer>(), offsets.len() * inputs.len()).to_vec();
        readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        data
    };
    let expected = offsets.iter().flat_map(|&x| inputs.iter().map(move |&input| software(input, x)));
    let mismatches = answers.iter().zip(expected).filter(|(actual, expected)| **actual != *expected).count();
    if mismatches != 0 {
        return Err(format!("{mismatches} GPU results differed in queue order").into());
    }
    let path = if indirect { "late-bound indirect" } else { "direct" };
    println!("{} exact GPU results across three fenced scene generations on two queues ({path})", answers.len());
    Ok(())
}
