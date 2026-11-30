//! Record the compute rewrite of a DXR instance array in list order.

use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Result;

pub(super) struct InstanceRebinder {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

impl InstanceRebinder {
    pub(super) fn new(device: &ID3D12Device, shader: &[u8]) -> Result<Self> {
        // SAFETY: the validated DXIL contains the root signature. Only
        // creation borrows it and the shader bytecode.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, shader)?;
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: shader.as_ptr().cast(),
                    BytecodeLength: shader.len(),
                },
                ..Default::default()
            };
            let pipeline = device.CreateComputePipelineState(&desc)?;
            Ok(Self { root, pipeline })
        }
    }

    /// The caller orders producers, initializes the four-byte status and
    /// keeps inputs, outputs and this pipeline alive through execution.
    /// Output is valid as a complete scene only with a zero status.
    #[allow(dead_code)] // Also exercised by the contiguous fixtures.
    pub(super) unsafe fn record(
        &self,
        list: &ID3D12GraphicsCommandList,
        instances: (u64, u32),
        mapping: (u64, u32),
        output: u64,
        status: u64,
    ) -> Result<()> {
        let words = [instances.1, mapping.1];
        let groups = words[0].div_ceil(64);
        if groups == 0 || groups > 65_535 || words[1] > u32::MAX / 16
            || [instances.0, mapping.0, output, status].iter().any(|&at| at == 0 || !at.is_multiple_of(4))
        {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pipeline);
            list.SetComputeRoot32BitConstants(0, 2, words.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, instances.0);
            list.SetComputeRootShaderResourceView(2, mapping.0);
            list.SetComputeRootUnorderedAccessView(3, output);
            list.SetComputeRootUnorderedAccessView(4, status);
            list.Dispatch(groups, 1, 1);
        }
        Ok(())
    }

    /// The first two words hold instance and mapping counts. The
    /// remaining words describe the guest address and its page directory.
    pub(super) unsafe fn record_paged(
        &self,
        list: &ID3D12GraphicsCommandList,
        heap: &ID3D12DescriptorHeap,
        words: &[u32; 8],
        [directory, mapping, output, status, requests]: [u64; 5],
    ) {
        unsafe {
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pipeline);
            list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, directory);
            list.SetComputeRootShaderResourceView(2, mapping);
            list.SetComputeRootUnorderedAccessView(3, output);
            list.SetComputeRootUnorderedAccessView(4, status);
            list.SetComputeRootUnorderedAccessView(5, requests);
            list.Dispatch(words[0].div_ceil(64), 1, 1);
        }
    }
}
