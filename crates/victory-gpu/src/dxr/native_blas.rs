//! Construct a native bottom-level acceleration structure from validated
//! host buffers. Geometry and primitive order follow the source descriptions.

use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::core::Result;

pub(super) fn triangles(
    position: u64,
    vertex_count: u32,
    indices: Option<(u64, u32)>,
    transform: u64,
    flags: D3D12_RAYTRACING_GEOMETRY_FLAGS,
) -> Option<D3D12_RAYTRACING_GEOMETRY_DESC> {
    let (index, index_count) = indices.unwrap_or((0, 0));
    if position == 0 || !position.is_multiple_of(4) || vertex_count == 0 || !transform.is_multiple_of(16)
        || (flags.0 & !3) != 0
        || match indices {
            Some(_) => index == 0 || !index.is_multiple_of(4) || index_count == 0 || !index_count.is_multiple_of(3),
            None => !vertex_count.is_multiple_of(3),
        }
    {
        return None;
    }
    Some(D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: flags,
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: transform,
                IndexFormat: if indices.is_some() { DXGI_FORMAT_R32_UINT } else { DXGI_FORMAT_UNKNOWN },
                IndexCount: index_count,
                IndexBuffer: index,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                VertexCount: vertex_count,
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: position, StrideInBytes: 12 },
                ..Default::default()
            },
        },
    })
}

pub(super) struct BottomLevel {
    pub(super) structure: ID3D12Resource,
    pub(super) scratch: ID3D12Resource,
}

impl BottomLevel {
    /// The caller orders the producers of the input buffers before this
    /// build and keeps both the inputs and returned resources alive
    /// through completion. The geometry descriptor slice is consumed
    /// while the command is recorded.
    pub(super) unsafe fn record(
        device: &ID3D12Device5,
        list: &ID3D12GraphicsCommandList4,
        geometry: &[D3D12_RAYTRACING_GEOMETRY_DESC],
        current_size: Option<u64>,
    ) -> Result<Self> {
        if geometry.is_empty() || geometry.len() > u32::MAX as usize {
            return Err(E_INVALIDARG.into());
        }
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            NumDescs: geometry.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: geometry.as_ptr() },
            ..Default::default()
        };
        let mut sizes = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut sizes) };
        if sizes.ResultDataMaxSizeInBytes == 0 || sizes.ScratchDataSizeInBytes == 0 {
            return Err(E_INVALIDARG.into());
        }
        let structure = buffer(device, sizes.ResultDataMaxSizeInBytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)?;
        let scratch = buffer(device, sizes.ScratchDataSizeInBytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        let postbuild = current_size.map(|destination| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
            DestBuffer: destination,
            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_CURRENT_SIZE,
        });
        unsafe {
            list.BuildRaytracingAccelerationStructure(&D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: structure.GetGPUVirtualAddress(),
                ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
                Inputs: inputs,
                ..Default::default()
            }, postbuild.as_ref().map(std::slice::from_ref));
        }
        Ok(Self { structure, scratch })
    }
}

pub(super) fn buffer(device: &ID3D12Device, bytes: u64, state: D3D12_RESOURCE_STATES) -> Result<ID3D12Resource> {
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut resource = None;
    // SAFETY: this allocates an ordinary device-local buffer.
    unsafe { device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut resource)? };
    resource.ok_or_else(|| E_INVALIDARG.into())
}
