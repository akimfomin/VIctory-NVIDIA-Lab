//! Bounded decoder check on geometry the title's rehydration call uses.
//! The decoded output is private and the title's builder still renders.

use super::gpu_commands::PagedDecoder;
use super::native_blas::{BottomLevel, triangles};
use super::native_bindings::Extent;
use super::packed_mesh::{MESHLET_INDEX_FORMAT, PACKED_POSITION_FORMAT};
use super::{BUILD_DESC_BYTES, ELEMENT_BYTES, BuildDesc, Geometry, Inputs, SizeAnswer, TOLD_SIZES, dword, geometries, qword, title_bytes};
use crate::host::{Host, HostList, host, transition};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

const MAX_BYTES: u64 = 4 << 20;
const MAX_ELEMENTS: u32 = 64 << 10;
const MAX_ATTEMPTS: u32 = 8;
static ATTEMPTS: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
struct Sample {
    indices: u32,
    vertices: u32,
    index: u64,
    position: u64,
    position_bytes: u32,
    stride: u32,
    format: u32,
    flags: u32,
    transform: u64,
    index_format: u32,
}

impl Sample {
    fn new(geom: Geometry) -> Option<Self> {
        let Geometry::Triangles {
            index_format, vertex_format: format, indices, vertices,
            index_buffer: index, vertex_buffer, vertex_stride, flags, transform,
        } = geom else { return None };
        let align = match index_format {
            0 if indices == 0 && index == 0 => 1,
            57 => 2,
            MESHLET_INDEX_FORMAT | 42 => 4,
            _ => return None,
        };
        let indices = if index_format == 0 { vertices } else { indices };
        let (width, header, stride) = match format {
            6 => (12, 0, u32::try_from(vertex_stride).ok()?),
            PACKED_POSITION_FORMAT => (8, 32, u32::try_from(vertex_stride).ok()?),
            _ => return None,
        };
        let step = if header != 0 { stride & 0x3fff } else { stride };
        let position = vertex_buffer.checked_sub(header)?;
        if indices == 0 || !indices.is_multiple_of(3) || indices > MAX_ELEMENTS
            || vertices == 0 || vertices > MAX_ELEMENTS || step < width || step > 0x3fff || !step.is_multiple_of(4)
            || (index_format != 0 && (!(1 << 32..1 << 40).contains(&index) || !index.is_multiple_of(align)))
            || !(1 << 32..1 << 40).contains(&position)
            || position & 3 != 0 || flags & !3 != 0
            || (transform != 0 && (!(1 << 32..=(1 << 40) - 48).contains(&transform) || !transform.is_multiple_of(16)))
        {
            return None;
        }
        let position_bytes = u64::from(vertices - 1) * u64::from(step) + u64::from(width) + header;
        if position_bytes > MAX_BYTES || position + position_bytes > 1 << 40 {
            return None;
        }
        if matches!(index_format, 42 | 57) && index + u64::from(indices) * align > 1 << 40 {
            return None;
        }
        Some(Self { indices, vertices, index, position, position_bytes: position_bytes as u32, stride, format, flags, transform, index_format })
    }

    fn index_bytes(self) -> u32 {
        match self.index_format {
            0 => return 0,
            42 => return self.indices * 4,
            57 => return (self.index as u32 & 3) + self.indices * 2,
            _ => {}
        }
        // Header, largest meshlet-record table, triangle codes, and the
        // farthest legal lookup in the 16-bit index lists. The GPU checks
        // each page it actually reads, including GPU-written sources.
        let encoding_limit = 12 + 16 * 0x1_ffff + 4 * u64::from(self.indices / 3) + 2 * (0x1_ffff + 128);
        let available = crate::shadow::in_buffer(self.index, 12)
            .and_then(|(base, len)| base.checked_add(len)?.checked_sub(self.index))
            .unwrap_or(encoding_limit);
        (available.min(encoding_limit).min((1 << 40) - self.index) & !3) as u32
    }
}

pub(super) fn queue(list: crate::object::This, count: u32, descs: u64) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("VICTORY_BVH_GPU_PROBE").is_some_and(|v| v == "1"))
        || ATTEMPTS.load(Relaxed) >= MAX_ATTEMPTS
    {
        return;
    }
    // Copy only descriptor values. Resolve the backing buffers in list
    // order, since the thin path records this work later.
    let sample = (0..u64::from(count.min(256)))
        .filter_map(|i| title_bytes(descs.checked_add(i * BUILD_DESC_BYTES as u64)?, BUILD_DESC_BYTES))
        .filter_map(|raw| Inputs::parse(&raw[8..]))
        .filter(|input| !input.top && input.count == 1)
        .find_map(|input| geometries(&input)?.into_iter().next().and_then(Sample::new));
    let Some(sample) = sample else { return };
    crate::list::external(list, Box::new(move |list, state| {
        if ATTEMPTS.fetch_update(Relaxed, Relaxed, |n| (n < MAX_ATTEMPTS).then_some(n + 1)).is_err() {
            return false;
        }
        match record(list, state, &[sample], None, None) {
            Ok(()) => true,
            Err(stage) => {
                tracing::info!(stage, "bvh GPU decoder probe skipped");
                false
            }
        }
    }));
}

pub(super) fn scene_enabled() -> bool {
    super::native_scene::enabled() && super::geometry_ready()
}

enum SceneWork {
    Bottom {
        samples: Vec<Sample>,
        address: u64,
        extent: Extent,
        requested: bool,
        compaction: bool,
    },
    Top(Inputs, u64, u64),
    Forget(u64, u64, super::native_scene::BuildEvidence),
}

// The native scene census saw compactable sources refused at 256 active
// builds. Keep the ordinary build budget separate and leave room for
// a larger burst of compactable sources before readback frees credits.
const COMPACTION_IN_FLIGHT: u32 = 384;
static COMPACTION_PENDING: AtomicU32 = AtomicU32::new(0);

struct CopyBuildCredit {
    returned: AtomicBool,
}

impl CopyBuildCredit {
    fn acquire() -> Option<Self> {
        COMPACTION_PENDING.fetch_update(Relaxed, Relaxed, |n| (n < COMPACTION_IN_FLIGHT).then_some(n + 1)).ok()?;
        Some(Self { returned: AtomicBool::new(false) })
    }

    fn finish(&self) {
        if !self.returned.swap(true, Relaxed) {
            COMPACTION_PENDING.fetch_sub(1, Relaxed);
        }
    }
}

impl Drop for CopyBuildCredit {
    fn drop(&mut self) {
        self.finish();
    }
}

fn compaction_intent(desc: &BuildDesc, answered: Option<u64>) -> bool {
    answered.is_some() && desc.source == 0 && desc.inputs.flags & super::PERFORM_UPDATE == 0
}

// The rehydration call names an alternate CPU view of the packed model.
// Its header covers the storage for the expanded version as well.
fn packed_source_extent(header: &[u8; 16]) -> Option<u64> {
    let flags = dword(header, 0);
    let nodes = u64::from(dword(header, 4));
    let leaves = u64::from(dword(header, 12));
    (flags & 0xffff == 6 && flags & 0x8100_0000 == 0x8100_0000
        && flags & 0x00f5_0000 == 0 && leaves > 0 && leaves <= nodes && nodes < 1 << 18)
        .then_some((nodes + 1) * 64)
}

fn packed_source_at(address: u64) -> Option<u64> {
    if address == 0 || !crate::texture::committed(address as *const u8, 16) {
        return None;
    }
    let mut header = [0; 16];
    // SAFETY: the destination is a private 16-byte buffer and the source
    // was readable when checked. A concurrent unmap is handled by safecopy.
    unsafe { crate::safecopy::copy(header.as_mut_ptr(), address as *const u8, header.len()) }
        .then(|| packed_source_extent(&header)).flatten()
}

pub(super) fn queue_scene(list: crate::object::This, count: u32, descs: u64, addresses: Option<u64>, answers: &[SizeAnswer]) {
    use super::native_scene::{self, BuildEvidence};
    static STATIC_BUILDS: AtomicU32 = AtomicU32::new(0);
    static DYNAMIC_BUILDS: AtomicU32 = AtomicU32::new(0);
    let rehydrate = addresses.is_some();
    let (stride, budget, counter) = if rehydrate { (BUILD_DESC_BYTES, 3072, &STATIC_BUILDS) }
        else { (ELEMENT_BYTES, 768, &DYNAMIC_BUILDS) };
    let count = count.min(4096) as usize;
    let mut work = Vec::new();
    let mut builds = 0;
    let mut parsed = 0;
    let mut have_extent = 0;
    let mut answered_extents = 0;
    let mut alias_addresses = 0;
    let mut alias_extents = 0;
    let mut tops = 0;
    let allocation_epoch = native_scene::allocation_epoch();
    for i in 0..count {
        let Some(raw) = descs.checked_add((i * stride) as u64).and_then(|at| title_bytes(at, stride)) else { continue };
        let Some(desc) = BuildDesc::parse(&raw) else { continue };
        if !(1 << 32..1 << 40).contains(&desc.dest) || !desc.dest.is_multiple_of(256) {
            continue;
        }
        parsed += 1;
        let geometry = geometries(&desc.inputs).unwrap_or_default();
        let reported = if !rehydrate {
            TOLD_SIZES.lock().unwrap_or_else(|e| e.into_inner()).sizes.get(&desc.inputs.key(&geometry)).copied()
        } else {
            None
        };
        let valid_extent = |&len: &u64| len >= 256 && len <= 16 << 20 && desc.dest + len <= 1 << 40;
        let alias = addresses.and_then(|at| at.checked_add((8 * i) as u64))
            .and_then(|at| title_bytes(at, 8)).map(|raw| qword(&raw, 0)).filter(|&at| at != 0);
        alias_addresses += usize::from(alias.is_some());
        let packed_bytes = if rehydrate && !desc.inputs.top {
            let at_dest = packed_source_at(desc.dest);
            let at_alias = alias.filter(|&at| at != desc.dest).and_then(packed_source_at);
            alias_extents += usize::from(at_alias.is_some());
            match (at_dest, at_alias) {
                (Some(first), Some(second)) if first != second => None,
                (dest, alias) => dest.or(alias),
            }
        } else {
            None
        };
        let begin = answers.partition_point(|a| a.index < i);
        let candidates = answers[begin..].iter().take_while(|a| a.index == i);
        let answered = answers.get(begin)
            .filter(|a| a.index == i && a.dest == desc.dest && valid_extent(&a.bytes))
            .filter(|first| candidates.clone().all(|a| a.dest == first.dest && a.bytes == first.bytes))
            .map(|a| a.bytes);
        let extent = if let Some(bytes) = packed_bytes.filter(valid_extent) {
            Extent::CopyBound(bytes)
        } else if let Some(bytes) = answered {
            answered_extents += 1;
            Extent::CopyBound(bytes)
        } else if let Some(bytes) = reported.filter(valid_extent) {
            Extent::Confirmed(bytes)
        } else {
            Extent::AddressOnly
        };
        have_extent += usize::from(!matches!(extent, Extent::AddressOnly));
        let span = extent.bytes();
        if desc.inputs.top {
            tops += 1;
            work.push(SceneWork::Top(desc.inputs, desc.dest, span));
        } else {
            let requested = !rehydrate && native_scene::wants_rebuild(desc.dest);
            let compaction = !rehydrate && compaction_intent(&desc, answered);
            let limit = if builds >= 24 {
                Some(BuildEvidence::RecordingBatchFull)
            } else if !requested && !compaction && counter.load(Relaxed) >= budget {
                Some(BuildEvidence::BuildBudgetSpent)
            } else {
                None
            };
            if let Some(reason) = limit {
                work.push(SceneWork::Forget(desc.dest, span, reason));
            } else if let Some(samples) = samples(&geometry) {
                work.push(SceneWork::Bottom { samples, address: desc.dest, extent, requested, compaction });
                builds += 1;
            } else {
                work.push(SceneWork::Forget(desc.dest, span, BuildEvidence::GeometryRejected));
            }
        }
    }
    static STATIC_LOG: AtomicU32 = AtomicU32::new(0);
    static DYNAMIC_LOG: AtomicU32 = AtomicU32::new(0);
    let log = if rehydrate { &STATIC_LOG } else { &DYNAMIC_LOG };
    if log.fetch_update(Relaxed, Relaxed, |n| (n < 4).then_some(n + 1)).is_ok() {
        tracing::info!(rehydrate, count, parsed, have_extent, answered_extents, alias_addresses, alias_extents, tops, builds, "bvh native scene input batches");
    }
    if work.is_empty() {
        return;
    }
    crate::list::external(list, Box::new(move |list, state| {
        let mut changed = false;
        for entry in work {
            match entry {
                SceneWork::Bottom { samples, address: at, extent: span, requested, compaction } => {
                    let targeted = requested && native_scene::take_rebuild(at);
                    let slot = if targeted { None } else {
                        counter.fetch_update(Relaxed, Relaxed, |n| (n < budget).then_some(n + 1)).ok()
                    };
                    if slot == Some(budget - 1) {
                        tracing::info!(rehydrate, budget, "bvh scene build budget reached");
                    }
                    let credit = if slot.is_none() && !targeted && compaction {
                        CopyBuildCredit::acquire()
                    } else { None };
                    let supplemental = credit.is_some();
                    let mut evidence = if compaction { BuildEvidence::CompactionBusy } else { BuildEvidence::BuildBudgetSpent };
                    if targeted || slot.is_some() || supplemental {
                        match record(list, state, &samples, Some((at, span, allocation_epoch)), credit) {
                            Ok(()) => {
                                if supplemental {
                                    static COPIES: AtomicU32 = AtomicU32::new(0);
                                    let count = COPIES.fetch_add(1, Relaxed) + 1;
                                    if count.is_power_of_two() {
                                        tracing::info!(count, "bvh supplemental compaction builds submitted");
                                    }
                                }
                                if targeted {
                                    static TARGETED: AtomicU32 = AtomicU32::new(0);
                                    let count = TARGETED.fetch_add(1, Relaxed) + 1;
                                    if count == 1 || count.is_multiple_of(64) {
                                        tracing::info!(count, "bvh scene requested models rebuilt");
                                    }
                                }
                                changed = true;
                                continue;
                            }
                            Err(stage) => {
                                evidence = BuildEvidence::RecordFailed;
                                static FAILED: AtomicU32 = AtomicU32::new(0);
                                if FAILED.fetch_update(Relaxed, Relaxed, |n| (n < 8).then_some(n + 1)).is_ok() {
                                    tracing::info!(stage, "bvh native model could not record");
                                }
                            }
                        }
                    }
                    native_scene::forget_bottom(list, at, span.bytes(), evidence);
                }
                SceneWork::Top(input, at, span) => {
                    native_scene::forget(list, at, span);
                    changed |= native_scene::record(list, state, input);
                }
                SceneWork::Forget(at, span, evidence) => native_scene::forget_bottom(list, at, span, evidence),
            }
        }
        changed
    }));
}

fn samples(geometries: &[Geometry]) -> Option<Vec<Sample>> {
    if !(1..=16).contains(&geometries.len()) {
        return None;
    }
    let samples: Vec<_> = geometries.iter().copied().map(Sample::new).collect::<Option<_>>()?;
    let bytes: u64 = samples.iter().map(|sample| {
        4 * u64::from(sample.indices) + 12 * u64::from(sample.vertices) + 64
    }).sum();
    (bytes <= 8 << 20).then_some(samples)
}

fn compile(host: &Host) -> windows::core::Result<PagedDecoder> {
    let source = concat!("#define DXR_PAGED_SOURCE 1\n", include_str!("decode_meshlet.hlsl"));
    let shader = crate::hlsl::dxc_compile_for("bvh paged meshlet decoder", source, "main", "cs_6_6")?;
    PagedDecoder::new(&host.device, &shader)
}

struct PreparedGeometry {
    source: Sample,
    index: ID3D12Resource,
    position: ID3D12Resource,
    index_bytes: u32,
    transform_offset: u64,
}

impl PreparedGeometry {
    fn new(host: &Host, source: Sample, diagnostic_scene: bool) -> Result<Self, &'static str> {
        let index_bytes = if diagnostic_scene && source.index_format == MESHLET_INDEX_FORMAT {
            source.index_bytes().min(source.indices * 4 + 65_536)
        } else {
            source.index_bytes()
        };
        let index = host.uav_buffer(u64::from(source.indices) * 4).ok_or("index-output")?;
        let vertices = u64::from(source.vertices) * 12;
        let transform_offset = vertices.next_multiple_of(16);
        let bytes = if source.transform == 0 { vertices } else { transform_offset + 48 };
        let position = host.uav_buffer(bytes).ok_or("position-output")?;
        Ok(Self { source, index, position, index_bytes, transform_offset })
    }

    fn append_ranges(&self, ranges: &mut Vec<(u64, u64)>) {
        let source = self.source;
        ranges.push((source.position, u64::from(source.position_bytes)));
        if self.index_bytes != 0 {
            ranges.push((source.index & !3, u64::from(self.index_bytes).next_multiple_of(4)));
        }
        if source.transform != 0 {
            ranges.push((source.transform, 48));
        }
    }

    fn descriptor(&self) -> Option<D3D12_RAYTRACING_GEOMETRY_DESC> {
        let source = self.source;
        // SAFETY: both buffers are live and owned by this preparation.
        let position = unsafe { self.position.GetGPUVirtualAddress() };
        let index = unsafe { self.index.GetGPUVirtualAddress() };
        let transform = if source.transform == 0 { 0 } else { position + self.transform_offset };
        triangles(
            position, source.vertices, Some((index, source.indices)), transform,
            D3D12_RAYTRACING_GEOMETRY_FLAGS(source.flags as i32),
        )
    }

    fn layout(&self, pages: &crate::memory::Ready, original: u64) -> [u32; 19] {
        let source = self.source;
        [
            self.index_bytes, source.position_bytes, source.indices, source.vertices, source.stride, source.format,
            source.index as u32, (source.index >> 32) as u32,
            source.position as u32, (source.position >> 32) as u32,
            pages.base, pages.copy_count, victory_shader::emit::MEMORY_PAGES,
            source.transform as u32, (source.transform >> 32) as u32, self.transform_offset as u32,
            source.index_format,
            original as u32, (original >> 32) as u32,
        ]
    }
}

fn record(
    list: &HostList, state: &crate::draw::State, samples: &[Sample],
    origin: Option<(u64, Extent, u64)>, credit: Option<CopyBuildCredit>,
) -> Result<(), &'static str> {
    let heap = super::native_scene::view_heap(state).ok_or("heap")?;
    let host = host().ok_or("device")?;
    let device = host.device.cast::<ID3D12Device5>().map_err(|_| "device-dxr")?;
    let native_list = list.list.cast::<ID3D12GraphicsCommandList4>().map_err(|_| "list-dxr")?;
    static DECODER: OnceLock<Option<PagedDecoder>> = OnceLock::new();
    let decoder = DECODER.get_or_init(|| match compile(host) {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(%error, "bvh GPU decoder unavailable");
            None
        }
    }).as_ref().ok_or("pipeline")?;
    // Prepare every geometry before recording the first command.
    let outputs = samples.iter().map(|&sample| PreparedGeometry::new(host, sample, origin.is_some()))
        .collect::<Result<Vec<_>, _>>()?;
    let descs = outputs.iter().map(PreparedGeometry::descriptor).collect::<Option<Vec<_>>>()
        .ok_or("native-layout")?;
    let mut ranges = Vec::with_capacity(outputs.len() * 3);
    for output in &outputs {
        output.append_ranges(&mut ranges);
    }
    if let Some((at, ..)) = origin {
        ranges.push((at, 64));
    }
    let status = host.uav_buffer(16).ok_or("status-output")?;
    let back = crate::texback::take_read_back(host, 16).ok_or("readback")?;
    let (zero, mapped) = list.upload(host, 16).ok_or("status-upload")?;
    let pages = crate::memory::ready(
        list, heap, crate::memory::Sources::Ranges(&ranges), &[], &[], crate::memory::Use::Reads, None,
    ).ok_or("pages")?;
    let l = &list.list;
    let common = D3D12_RESOURCE_STATE_COMMON;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let copy_to = D3D12_RESOURCE_STATE_COPY_DEST;
    let copy_from = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let shader = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    // SAFETY: each address has a resource retained by the recording.
    // Any decode error prevents publication of the entire structure.
    let completion = unsafe {
        mapped.write_bytes(0, 16);
        l.ResourceBarrier(&[crate::indirect::uav_barrier(), transition(&status, common, copy_to)]);
        l.CopyBufferRegion(&status, 0, &zero, 0, 16);
        l.ResourceBarrier(&[transition(&status, copy_to, uav)]);
        let decode_time = crate::cardmeter::begin_named(l, "native RT BLAS geometry decode");
        for (geometry, output) in outputs.iter().enumerate() {
            l.ResourceBarrier(&[transition(&output.index, common, uav), transition(&output.position, common, uav)]);
            let original = if geometry == 0 { origin.map_or(0, |(at, _, _)| at) } else { 0 };
            decoder.record(l, &heap.heap, &output.layout(&pages, original), pages.directory, [
                output.index.GetGPUVirtualAddress(), output.position.GetGPUVirtualAddress(), status.GetGPUVirtualAddress(),
            ]);
            l.ResourceBarrier(&[transition(&output.index, uav, shader), transition(&output.position, uav, shader)]);
        }
        crate::cardmeter::end(l, decode_time);
        let build_time = crate::cardmeter::begin_named(l, "native RT BLAS build");
        let completion = match BottomLevel::record(&device, &native_list, &descs, Some(status.GetGPUVirtualAddress() + 8)) {
            Ok(bottom) => {
                list.keep(&bottom.structure);
                list.keep(&bottom.scratch);
                origin.map(|(at, span, epoch)| super::native_scene::prepare_bottom(list, at, span, epoch, bottom.structure))
            }
            Err(error) => {
                tracing::info!(%error, "bvh private native build unavailable");
                None
            }
        };
        crate::cardmeter::end(l, build_time);
        l.ResourceBarrier(&[transition(&status, uav, copy_from)]);
        l.CopyBufferRegion(back.resource(), 0, &status, 0, 16);
        l.ResourceBarrier(&[transition(&status, copy_from, common)]);
        for output in &outputs {
            l.ResourceBarrier(&[transition(&output.index, shader, common), transition(&output.position, shader, common)]);
            list.keep(&output.index);
            list.keep(&output.position);
        }
        completion
    };
    list.keep(&status);
    list.keep(&heap.heap);
    if let Some((at, span, _)) = origin
        && completion.is_none()
    {
        super::native_scene::forget(list, at, span.bytes());
    }
    let indices: u32 = samples.iter().map(|s| s.indices).sum();
    let vertices: u32 = samples.iter().map(|s| s.vertices).sum();
    list.defer_bvh_status(back, move |status, guest_bytes, native_bytes| {
        if let Some(credit) = &credit {
            credit.finish();
        }
        if let Some(completed) = &completion {
            completed(status, guest_bytes, native_bytes);
        } else {
            tracing::info!(status, indices, vertices, native_bytes, "bvh GPU decoder probe completed");
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplemental_credit_is_returned_after_gpu_or_on_abandonment() {
        let first = CopyBuildCredit::acquire().unwrap();
        assert_eq!(COMPACTION_PENDING.load(Relaxed), 1);
        first.finish();
        let second = CopyBuildCredit::acquire().unwrap();
        drop(first);
        assert_eq!(COMPACTION_PENDING.load(Relaxed), 1);
        drop(second);
        assert_eq!(COMPACTION_PENDING.load(Relaxed), 0);
    }

    #[test]
    fn compiles_with_the_engine_dxc_and_creates_the_hardware_pipeline() {
        if std::env::var_os("VICTORY_TEST_BVH_DXC").is_none() {
            return;
        }
        let host = host().expect("a D3D12 host is required");
        compile(host).expect("the device must support the paged compute shader");
        let heap = crate::descriptor::host::HostHeap::for_dxr_probe().expect("private probe heap");
        assert_eq!(heap.dynamic(crate::memory::COPIES + 1), Some(1));
    }

    #[test]
    fn alternate_view_only_supplies_a_bounded_packed_structure_extent() {
        let header = |flags: u32, nodes: u32, leaves: u32| {
            let mut bytes = [0u8; 16];
            bytes[..4].copy_from_slice(&flags.to_le_bytes());
            bytes[4..8].copy_from_slice(&nodes.to_le_bytes());
            bytes[12..16].copy_from_slice(&leaves.to_le_bytes());
            bytes
        };
        assert_eq!(packed_source_extent(&header(0x8102_0006, 7, 2)), Some(512));
        assert_eq!(packed_source_extent(&header(0x8002_0006, 7, 2)), None);
        assert_eq!(packed_source_extent(&header(0x8102_0006, 7, 8)), None);
        assert_eq!(packed_source_extent(&header(0x8102_0006, 1 << 18, 2)), None);
    }

    #[test]
    fn bounds_packed_header_stride_and_dispatch() {
        let make = |vertices, vertex_stride| Geometry::Triangles {
            flags: 0, transform: 0, index_format: MESHLET_INDEX_FORMAT, vertex_format: PACKED_POSITION_FORMAT,
            indices: 6, vertices, index_buffer: 0x2_0000_0000, vertex_buffer: 0x2_0001_0000, vertex_stride,
        };
        let got = Sample::new(make(4, 0x8008)).unwrap();
        assert_eq!(got.position, 0x2_0000_ffe0);
        assert_eq!(got.position_bytes, 64);
        assert_eq!(got.stride, 0x8008);
        assert!(Sample::new(make(4, 0x8004)).is_none());
        assert!(Sample::new(make(MAX_ELEMENTS, 0x83fc)).is_none());
        assert!(Sample::new(make(MAX_ELEMENTS + 1, 0x8008)).is_none());
    }

    #[test]
    fn requires_a_complete_aligned_transform_range() {
        let make = |transform| Geometry::Triangles {
            flags: 0, transform, index_format: MESHLET_INDEX_FORMAT, vertex_format: PACKED_POSITION_FORMAT,
            indices: 6, vertices: 4, index_buffer: 0x2_0000_0000, vertex_buffer: 0x2_0001_0000, vertex_stride: 0x8008,
        };
        let last = (1 << 40) - 48;
        assert_eq!(Sample::new(make(last)).unwrap().transform, last);
        assert!(Sample::new(make(last + 4)).is_none());
        assert!(Sample::new(make(last + 16)).is_none());
    }

    #[test]
    fn mixed_geometry_keeps_order_and_rejects_a_partial_description() {
        let make = |index_format, indices, index_buffer| Geometry::Triangles {
            flags: 0, transform: 0, index_format, vertex_format: 6, indices, vertices: 3,
            index_buffer, vertex_buffer: 0x2_0001_0000, vertex_stride: 12,
        };
        let raw = make(57, 3, 0x2_0000_fffe);
        let unindexed = make(0, 0, 0);
        let both = samples(&[raw, unindexed]).unwrap();
        assert_eq!(both[0].index_bytes(), 8);
        assert_eq!(both[1].index_bytes(), 0);
        assert_eq!(both[1].indices, 3);
        assert!(samples(&[raw, make(57, 3, 0x2_0000_ffff)]).is_none());
    }
}
