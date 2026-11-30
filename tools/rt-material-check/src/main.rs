use std::error::Error;
use std::ffi::c_void;
use std::mem::{ManuallyDrop, size_of, size_of_val};
use std::path::Path;
use std::ptr::{copy_nonoverlapping, null_mut};

use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

#[allow(dead_code)]
#[path = "../../../crates/victory-shader/src/bvh.rs"]
mod bvh;

#[path = "../../../crates/victory-gpu/src/dxr/native_blas.rs"]
mod native_blas;

#[path = "../../../crates/victory-gpu/src/dxr/native_tlas.rs"]
mod native_tlas;

mod queue_order;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const VERTICES: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]];
const REAR: u32 = 0x10;
const FRONT: u32 = 0x20;
const CULL_NON_OPAQUE: u32 = 0x80;
type Answer = [u32; 8];

#[repr(C)]
#[derive(Clone, Copy)]
struct Probe {
    origin: [f32; 3],
    tmin: f32,
    direction_z: f32,
    extent: f32,
    mask: u32,
    flags: u32,
}

fn probe(x: f32, mask: u32) -> Probe {
    Probe {
        origin: [x, 0.25, 0.0], tmin: 0.0, direction_z: 1.0, extent: 8.0, mask, flags: 0,
    }
}

fn probes() -> [Probe; 15] {
    let center = probe(0.25, 3);
    [
        center,
        probe(0.25, 2),
        probe(0.25, 4),
        probe(2.25, 3),
        Probe { extent: 3.0, ..center },
        Probe { tmin: 3.5, ..center },
        Probe { flags: REAR, ..center },
        Probe { flags: FRONT, ..center },
        Probe { origin: [0.25, 0.25, 6.0], direction_z: -1.0, flags: FRONT, ..center },
        Probe { origin: [0.375, 0.125, 0.0], ..center },
        probe(0.625, 3),
        probe(0.375, 1),
        probe(2.625, 3),
        Probe { flags: CULL_NON_OPAQUE, ..probe(0.625, 3) },
        Probe { flags: CULL_NON_OPAQUE, ..probe(2.625, 1) },
    ]
}

fn software(input: Probe, near_x: f32) -> Answer {
    let ray = bvh::Ray::new(input.origin, [0.0, 0.0, input.direction_z], input.extent);
    let front = input.direction_z > 0.0;
    if (front && input.flags & FRONT != 0) || (!front && input.flags & REAR != 0) {
        return [0; 8];
    }
    let mut best = ray.extent;
    let mut answer = [0; 8];
    for (id, mask, x, z) in [(11, 1, near_x, 2.0), (22, 2, 0.0, 4.0)] {
        if input.mask & mask == 0 {
            continue;
        }
        let vertices = VERTICES.map(|[vx, vy, vz]| [vx + x, vy, vz + z]);
        let [numerator, denominator, u, v] = bvh::triangle(&vertices, &ray);
        let distance = numerator / denominator;
        if id == 11 && (input.flags & CULL_NON_OPAQUE != 0 || v / denominator < 0.5) {
            continue;
        }
        if distance >= input.tmin && distance < best {
            best = distance;
            answer = [1, id, 0, 0, distance.to_bits(), (u / denominator).to_bits(),
                      (v / denominator).to_bits(), u32::from(front)];
        }
    }
    answer
}

fn buffer(device: &ID3D12Device5, bytes: u64, heap: D3D12_HEAP_TYPE,
          state: D3D12_RESOURCE_STATES) -> Result<ID3D12Resource> {
    let props = D3D12_HEAP_PROPERTIES {
        Type: heap, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default()
    };
    let mut flags = D3D12_RESOURCE_FLAG_NONE;
    if heap == D3D12_HEAP_TYPE_DEFAULT {
        flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1,
        DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default()
    };
    let mut resource = None;
    // SAFETY: both descriptors live through creation, and resource is a
    // writable COM out parameter of the requested type.
    unsafe {
        device.CreateCommittedResource(
            &props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut resource,
        )?;
    }
    resource.ok_or_else(|| "CreateCommittedResource produced no resource".into())
}

fn upload<T>(device: &ID3D12Device5, data: &[T]) -> Result<ID3D12Resource> {
    let bytes = size_of_val(data);
    let resource = buffer(device, bytes as u64, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)?;
    let mut mapped: *mut c_void = null_mut();
    let empty = D3D12_RANGE { Begin: 0, End: 0 };
    let written = D3D12_RANGE { Begin: 0, End: bytes };
    // SAFETY: this upload resource has exactly bytes writable bytes. Map
    // supplies its independent destination, and the caller's initialized
    // vertex, instance or probe array supplies the entire source range.
    unsafe {
        resource.Map(0, Some(&empty), Some(&mut mapped))?;
        copy_nonoverlapping(data.as_ptr().cast::<u8>(), mapped.cast::<u8>(), bytes);
        resource.Unmap(0, Some(&written));
    }
    Ok(resource)
}

fn address(buffer: &ID3D12Resource) -> u64 {
    // SAFETY: callers pass live buffer resources made by this fixture.
    unsafe { buffer.GetGPUVirtualAddress() }
}

fn instance(blas: &ID3D12Resource, id: u32, mask: u32, x: f32, z: f32)
    -> D3D12_RAYTRACING_INSTANCE_DESC {
    D3D12_RAYTRACING_INSTANCE_DESC {
        Transform: [1.0, 0.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, z],
        _bitfield1: id | (mask << 24),
        _bitfield2: 0,
        AccelerationStructure: address(blas),
    }
}

fn uav_barrier(list: &ID3D12GraphicsCommandList4) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
            pResource: ManuallyDrop::new(None),
        }) },
        ..Default::default()
    };
    // SAFETY: the open list supports UAV barriers. A null resource orders
    // all UAV accesses, including the acceleration structure builds.
    unsafe { list.ResourceBarrier(&[barrier]); }
}

fn compute_pipeline(device: &ID3D12Device5, root: &ID3D12RootSignature, shader: &[u8]) -> Result<ID3D12PipelineState> {
    let mut pipeline = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: ManuallyDrop::new(Some(root.clone())),
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: shader.as_ptr().cast(), BytecodeLength: shader.len(),
        },
        ..Default::default()
    };
    // SAFETY: the shader slice and root signature live through creation.
    // Release the descriptor's cloned COM reference exactly once afterward.
    unsafe {
        let result = device.CreateComputePipelineState(&pipeline);
        ManuallyDrop::drop(&mut pipeline.pRootSignature);
        Ok(result?)
    }
}

fn transition(list: &ID3D12GraphicsCommandList4, resource: &ID3D12Resource,
              from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) {
        let mut barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: ManuallyDrop::new(Some(resource.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: from, StateAfter: to,
                }),
            },
            ..Default::default()
        };
        // SAFETY: the caller provides the current and next state for this
        // live resource. The open list consumes the barrier descriptor
        // before its temporary COM reference is released.
        unsafe {
            list.ResourceBarrier(std::slice::from_ref(&barrier));
            ManuallyDrop::drop(&mut (&mut *barrier.Anonymous.Transition).pResource);
        }
}

fn finish(list: &ID3D12GraphicsCommandList4, queue: &ID3D12CommandQueue, fence: &ID3D12Fence) -> Result<()> {
    // SAFETY: the direct list and queue are from the same device. The
    // caller retains all referenced resources across submission and the
    // fence wait. The event belongs to this call and is closed once.
    unsafe {
        list.Close()?;
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
        queue.Signal(fence, 1)?;
    }
    wait_fence(fence, 1)
}

fn wait_fence(fence: &ID3D12Fence, value: u64) -> Result<()> {
    // SAFETY: the event belongs to this wait and is closed once.
    unsafe {
        let event = CreateEventW(None, false, false, None)?;
        let waiting = fence.SetEventOnCompletion(value, event);
        let ended = if waiting.is_ok() { WaitForSingleObject(event, 20_000) } else { WAIT_OBJECT_0 };
        CloseHandle(event)?;
        waiting?;
        if ended != WAIT_OBJECT_0 || fence.GetCompletedValue() != value {
            return Err("The GPU fence did not complete".into());
        }
    }
    Ok(())
}

struct Refit {
    original: ID3D12Resource,
    updated: ID3D12Resource,
    _scratch: ID3D12Resource,
}

fn refit_triangle(device: &ID3D12Device5, list: &ID3D12GraphicsCommandList4,
                  triangles: [D3D12_RAYTRACING_GEOMETRY_DESC; 2]) -> Result<Refit> {
    let mut layout = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE,
        NumDescs: 1,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: &triangles[0] },
    };
    let mut sizes = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: the initialized descriptor array outlives the size query.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&layout, &mut sizes) };
    if sizes.ResultDataMaxSizeInBytes == 0 || sizes.ScratchDataSizeInBytes == 0 || sizes.UpdateScratchDataSizeInBytes == 0 {
        return Err("Driver did not provide both BLAS build and update sizes".into());
    }
    let rtas = D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE;
    let original = buffer(device, sizes.ResultDataMaxSizeInBytes, D3D12_HEAP_TYPE_DEFAULT, rtas)?;
    let updated = buffer(device, sizes.ResultDataMaxSizeInBytes, D3D12_HEAP_TYPE_DEFAULT, rtas)?;
    let scratch = buffer(device, sizes.ScratchDataSizeInBytes.max(sizes.UpdateScratchDataSizeInBytes),
                         D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
    let mut build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
        DestAccelerationStructureData: address(&original),
        ScratchAccelerationStructureData: address(&scratch),
        Inputs: layout,
        ..Default::default()
    };
    // SAFETY: the two descriptions use the same non-indexed triangle
    // topology and flags. Their upload buffers remain alive until the
    // fence. The UAV barrier orders both the source BLAS and reused
    // scratch before the out-of-place update.
    unsafe {
        list.BuildRaytracingAccelerationStructure(&build, None);
        uav_barrier(list);
        layout.Flags |= D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE;
        layout.Anonymous.pGeometryDescs = &triangles[1];
        build.Inputs = layout;
        build.SourceAccelerationStructureData = address(&original);
        build.DestAccelerationStructureData = address(&updated);
        list.BuildRaytracingAccelerationStructure(&build, None);
        uav_barrier(list);
    }
    Ok(Refit { original, updated, _scratch: scratch })
}

fn run(root_path: &Path, shader_path: &Path, refit: bool) -> Result<()> {
    let root_blob = std::fs::read(root_path)?;
    let shader = std::fs::read(shader_path)?;
    let inputs = probes();
    let output_bytes = (size_of::<Answer>() * inputs.len()) as u64;
    let mut device: Option<ID3D12Device5> = None;
    // SAFETY: the device out parameter matches the requested interface.
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device)?; }
    let device = device.ok_or("No D3D12 device")?;
    // SAFETY: the serialized signature bytes live through creation.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &root_blob)? };
    let pipeline = compute_pipeline(&device, &root, &shader)?;
    // SAFETY: the queue descriptor is valid for a direct list on this device.
    let queue: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
        Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default()
    })? };
    // SAFETY: the allocator matches the direct list created below.
    let allocator: ID3D12CommandAllocator =
        unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)? };
    // SAFETY: the allocator and compute pipeline belong to this device
    // and are retained until the submitted direct list completes.
    let list: ID3D12GraphicsCommandList4 = unsafe {
        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pipeline)?
    };
    // SAFETY: the zero-initialized fence is signaled by this direct queue.
    let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };

    let vertices = upload(&device, &VERTICES)?;
    let probes = upload(&device, &inputs)?;
    let geometry = native_blas::triangles(
        address(&vertices), VERTICES.len() as u32, None, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
    ).ok_or("Invalid triangle buffers")?;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let postbuild = buffer(&device, 8, D3D12_HEAP_TYPE_DEFAULT, uav)?;
    // SAFETY: the triangle input and eight-byte postbuild output are
    // live for the entire submitted list. The output is in UAV state.
    let bottom = unsafe { native_blas::BottomLevel::record(&device, &list, &[geometry], Some(address(&postbuild)))? };
    assert_ne!(address(&bottom.scratch), 0);
    uav_barrier(&list);

    let shifted = VERTICES.map(|[x, y, z]| [x + 2.0, y, z]);
    let moved_vertices = if refit { Some(upload(&device, &shifted)?) } else { None };
    let refit = moved_vertices.as_ref().map(|moved_vertices| {
        let shifted = native_blas::triangles(
            address(moved_vertices), VERTICES.len() as u32, None, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        ).ok_or("Invalid updated triangle buffer")?;
        refit_triangle(&device, &list, [geometry, shifted])
    }).transpose()?;
    let descs = |near_blas, near_x| {
        let mut near = instance(near_blas, 11, 1, near_x, 2.0);
        near._bitfield2 = (D3D12_RAYTRACING_INSTANCE_FLAG_FORCE_NON_OPAQUE.0 as u32) << 24;
        [near, instance(&bottom.structure, 22, 2, 0.0, 4.0)]
    };
    let initial_blas = refit.as_ref().map_or(&bottom.structure, |pair| &pair.original);
    let initial = upload(&device, &descs(initial_blas, 0.0))?;
    let moved = upload(&device, &match &refit {
        Some(pair) => descs(&pair.updated, 0.0),
        None => descs(&bottom.structure, 2.0),
    })?;
    let expected_offsets: &[f32] = if refit.is_some() { &[0.0, 2.0, 0.0] } else { &[0.0, 2.0] };
    let passes = expected_offsets.len();
    let answer_bytes = passes as u64 * output_bytes;
    // SAFETY: initial is an aligned upload of two complete descriptors.
    // Their BLAS is ordered by the preceding UAV barrier and retained.
    let tlas = unsafe { native_tlas::TopLevel::record(&device, &list, address(&initial), 2, 0)? };
    let result = buffer(&device, output_bytes, D3D12_HEAP_TYPE_DEFAULT, uav)?;
    let total_bytes = answer_bytes + 8;
    let readback = buffer(&device, total_bytes, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?;
    let copy_source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    // SAFETY: root views name live resources in the states required by
    // the shader. Each dispatch initializes one answer per input. Copies
    // fit in each answer slice and the trailing eight-byte slot.
    unsafe {
        list.SetPipelineState(&pipeline);
        list.SetComputeRootSignature(&root);
        list.SetComputeRootShaderResourceView(0, address(&tlas.structure));
        list.SetComputeRootShaderResourceView(1, address(&probes));
        list.SetComputeRootUnorderedAccessView(2, address(&result));
        for pass in 0..passes {
            if pass > 0 {
                let instances = if pass == 1 { &moved } else { &initial };
                assert!(tlas.update(&list, address(instances), 1).is_err());
                tlas.update(&list, address(instances), 2)?;
            }
            uav_barrier(&list);
            list.Dispatch(inputs.len() as u32, 1, 1);
            transition(&list, &result, uav, copy_source);
            list.CopyBufferRegion(&readback, pass as u64 * output_bytes, &result, 0, output_bytes);
            if pass + 1 < passes {
                transition(&list, &result, copy_source, uav);
                uav_barrier(&list);
            }
        }
        transition(&list, &postbuild, uav, copy_source);
        list.CopyBufferRegion(&readback, answer_bytes, &postbuild, 0, 8);
        finish(&list, &queue, &fence)?;
    }
    let mut mapped: *mut c_void = null_mut();
    let range = D3D12_RANGE { Begin: 0, End: total_bytes as usize };
    // SAFETY: finish observed the fence for all dispatches and
    // copies. The mapping starts at the aligned buffer base, covers
    // every answer array and the final u64, and stays valid until Unmap.
    let (answers, built) = unsafe {
        readback.Map(0, Some(&range), Some(&mut mapped))?;
        let answers = std::slice::from_raw_parts(mapped.cast::<Answer>(), passes * inputs.len()).to_vec();
        let built = mapped.cast::<u8>().add(answer_bytes as usize).cast::<u64>().read_unaligned();
        readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        (answers, built)
    };
    // SAFETY: bottom.structure is the live buffer allocated for this BLAS.
    let capacity = unsafe { bottom.structure.GetDesc().Width };
    assert!(built > 0 && built <= capacity);
    let mut failures = 0;
    for (pass, &near_x) in expected_offsets.iter().enumerate() {
        for (i, input) in inputs.iter().enumerate() {
            let observed = answers[pass * inputs.len() + i];
            let expected = software(*input, near_x);
            if observed != expected {
                eprintln!("pass={pass} case={i} expected={expected:08x?} observed={observed:08x?}");
                failures += 1;
            }
        }
    }
    if failures != 0 {
        return Err(format!("{failures} GPU results differed").into());
    }
    let changed = answers[..inputs.len()].iter().zip(&answers[inputs.len()..])
        .filter(|(before, after)| before != after).count();
    assert!(changed > 0);
    assert_eq!(answers[0][1], 22, "transparent near hit must reveal the opaque rear hit");
    assert_eq!(answers[10][1], 11, "accepted near material must be the nearest hit");
    assert_eq!(answers[11][0], 0, "a transparent hit without a rear candidate must miss");
    assert_eq!(answers[inputs.len() + 12][1], 11, "the moved non-opaque instance must accept the same material");
    if refit.is_some() {
        assert_eq!(&answers[..inputs.len()], &answers[2 * inputs.len()..]);
        println!("{} exact GPU results; {} rays changed after BLAS refit; the original BLAS still agrees", answers.len(), changed);
    } else {
        println!("{} exact GPU results; {} rays changed after the in-place TLAS update", answers.len(), changed);
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().collect();
    match args.as_slice() {
        [_, root, shader] => run(Path::new(root), Path::new(shader), false),
        [_, root, shader, mode] if mode == "refit" => run(Path::new(root), Path::new(shader), true),
        [_, _, _, mode] if mode == "replay-gate" => queue_order::replay_gate(),
        [_, root, shader, mode] if matches!(mode.to_str(), Some("queue" | "queue-stale" | "queue-indirect" | "queue-indirect-stale")) => {
            let stale = mode == "queue-stale" || mode == "queue-indirect-stale";
            let indirect = mode == "queue-indirect" || mode == "queue-indirect-stale";
            queue_order::run(Path::new(root), Path::new(shader), stale, indirect)
        }
        _ => Err("usage: bvh64-native-check ROOT_SIGNATURE SHADER [refit|queue]".into()),
    }
}
