//! Bind the paged geometry decoder with the active D3D12 view heap.

use windows::Win32::Graphics::Direct3D12::*;

pub(super) struct PagedDecoder {
    pub(super) root: ID3D12RootSignature,
    pub(super) pipeline: ID3D12PipelineState,
}

impl PagedDecoder {
    pub(super) fn new(device: &ID3D12Device, shader: &[u8]) -> windows::core::Result<Self> {
        // SAFETY: the DXIL contains the compute root signature. The PSO
        // descriptor borrows it and the shader bytes for creation only.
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

    /// The caller keeps the heap, pipelines and GPU addresses alive until
    /// the list finishes. The directory is bound as a root SRV, the three
    /// output addresses as root UAVs. The heap is bound before the root
    /// signature, as required for directly indexed resources.
    pub(super) unsafe fn record(
        &self,
        list: &ID3D12GraphicsCommandList,
        heap: &ID3D12DescriptorHeap,
        layout: &[u32; 19],
        directory: u64,
        [indices, positions, status]: [u64; 3],
    ) {
        unsafe {
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pipeline);
            list.SetComputeRoot32BitConstants(0, layout.len() as u32, layout.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, directory);
            list.SetComputeRootUnorderedAccessView(2, indices);
            list.SetComputeRootUnorderedAccessView(3, positions);
            list.SetComputeRootUnorderedAccessView(4, status);
            list.Dispatch(layout[2].max(layout[3]).div_ceil(64), 1, 1);
        }
    }
}
