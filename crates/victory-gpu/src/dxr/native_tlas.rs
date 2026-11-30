//! Native top-level build and in-place update of an already-validated
//! instance array. The caller verifies its bindings before using the scene.

use super::native_blas::buffer;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Result;

pub(super) struct TopLevel {
    pub(super) structure: ID3D12Resource,
    pub(super) scratch: ID3D12Resource,
    count: u32,
}

impl TopLevel {
    /// The caller provides a complete instance array of `count` entries
    /// and keeps every BLAS it references alive through traversal.
    pub(super) unsafe fn record(
        device: &ID3D12Device5,
        list: &ID3D12GraphicsCommandList4,
        instances: u64,
        count: u32,
        current_size: u64,
    ) -> Result<Self> {
        check(instances, count)?;
        let mut sizes = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs(instances, count), &mut sizes) };
        if sizes.ResultDataMaxSizeInBytes == 0 || sizes.ScratchDataSizeInBytes == 0
            || sizes.UpdateScratchDataSizeInBytes == 0
        {
            return Err(E_INVALIDARG.into());
        }
        let structure = buffer(device, sizes.ResultDataMaxSizeInBytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)?;
        let scratch = buffer(device, sizes.ScratchDataSizeInBytes.max(sizes.UpdateScratchDataSizeInBytes),
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        let scene = Self { structure, scratch, count };
        unsafe { scene.write(list, instances, false, current_size) };
        Ok(scene)
    }

    /// The instance count and active/inactive positions remain fixed.
    /// Order the earlier build and readers before recording this update.
    #[allow(dead_code)] // Enables reuse once the instance set can be compared.
    pub(super) unsafe fn update(
        &self,
        list: &ID3D12GraphicsCommandList4,
        instances: u64,
        count: u32,
    ) -> Result<()> {
        check(instances, count)?;
        if count != self.count {
            return Err(E_INVALIDARG.into());
        }
        unsafe { self.write(list, instances, true, 0) };
        Ok(())
    }

    unsafe fn write(&self, list: &ID3D12GraphicsCommandList4, instances: u64, update: bool, current_size: u64) {
        let mut layout = inputs(instances, self.count);
        let dest = unsafe { self.structure.GetGPUVirtualAddress() };
        let source = if update {
            layout.Flags |= D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE;
            dest
        } else {
            0
        };
        let postbuild = (current_size != 0).then_some(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
            DestBuffer: current_size,
            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_CURRENT_SIZE,
        });
        unsafe {
            list.BuildRaytracingAccelerationStructure(&D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: dest,
                SourceAccelerationStructureData: source,
                ScratchAccelerationStructureData: self.scratch.GetGPUVirtualAddress(),
                Inputs: layout,
            }, postbuild.as_ref().map(std::slice::from_ref));
        }
    }
}

fn check(instances: u64, count: u32) -> Result<()> {
    if instances == 0 || !instances.is_multiple_of(u64::from(D3D12_RAYTRACING_INSTANCE_DESCS_BYTE_ALIGNMENT))
        || count == 0 || count > D3D12_RAYTRACING_MAX_INSTANCES_PER_TOP_LEVEL_ACCELERATION_STRUCTURE
    {
        return Err(E_INVALIDARG.into());
    }
    Ok(())
}

fn inputs(instances: u64, count: u32) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE,
        NumDescs: count,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances },
    }
}
