//! Shadow the game's scene builds and verify the native result. The live
//! renderer keeps its original structures until the shadow covers the
//! entire pass and the native shader binding is available.

use super::instance_commands::InstanceRebinder;
use super::gpu_commands::PagedDecoder;
use super::native_bindings::{AllocationEpochs, Bindings, CompactPending, Extent, Pending};
use super::native_tlas::TopLevel;
use super::Inputs;
use crate::host::{HostList, host, transition};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::{Acquire, Release, AcqRel, Relaxed}};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

const MAX_BINDINGS: usize = 4096;
const MAX_INSTANCES: u32 = 65_535;
const MAX_CHECKS: u32 = 16;
const MIN_MODELS: u32 = 384;
const FRAME_SPACING: u64 = 32;
const STARTUP_CHECKS: u32 = 4;
const LIVE_FRAME_SPACING: u64 = 96;
const REQUESTS_PER_SCENE: usize = 1024;
const REQUEST_LIFETIME: u64 = 240;
const REBUILDS_PER_FRAME: u32 = 16;
const MAX_COPY_DESTINATIONS: usize = 65_536;
const MAX_BUILD_ORIGINS: usize = 65_536;
static PUBLISHED: AtomicU32 = AtomicU32::new(0);
static LAST_PUBLISHED: AtomicU64 = AtomicU64::new(0);
static CADENCE: Mutex<SceneCadence> = Mutex::new(SceneCadence { checks: 0, last_count: 0, next_frame: 0 });
static REBUILDS: LazyLock<Mutex<RebuildQueue>> = LazyLock::new(|| Mutex::new(RebuildQueue::default()));

#[derive(Default)]
struct RebuildQueue {
    requested: HashMap<u64, u64>,
    frame: u64,
    builds: u32,
}

impl RebuildQueue {
    fn remember(&mut self, frame: u64, addresses: &[u64]) {
        self.requested.retain(|_, until| *until >= frame);
        for &address in addresses {
            if !(1 << 32..1 << 40).contains(&address) || !address.is_multiple_of(256) {
                continue;
            }
            if self.requested.len() >= REQUESTS_PER_SCENE * 2 && !self.requested.contains_key(&address) {
                continue;
            }
            self.requested.insert(address, frame.saturating_add(REQUEST_LIFETIME));
        }
    }

    fn wants(&self, frame: u64, address: u64) -> bool {
        self.requested.get(&address).is_some_and(|&until| until >= frame)
    }

    fn take(&mut self, frame: u64, address: u64) -> bool {
        if self.frame != frame {
            self.frame = frame;
            self.builds = 0;
        }
        if self.builds >= REBUILDS_PER_FRAME || !self.wants(frame, address) {
            return false;
        }
        self.requested.remove(&address);
        self.builds += 1;
        true
    }
}

pub(super) fn wants_rebuild(address: u64) -> bool {
    REBUILDS.lock().unwrap_or_else(|e| e.into_inner()).wants(crate::frame::current(), address)
}

pub(super) fn take_rebuild(address: u64) -> bool {
    REBUILDS.lock().unwrap_or_else(|e| e.into_inner()).take(crate::frame::current(), address)
}

struct SceneCadence {
    checks: u32,
    last_count: u32,
    next_frame: u64,
}

impl SceneCadence {
    fn allow(&mut self, frame: u64, models: u32, last_publish: u64) -> bool {
        if self.checks >= MAX_CHECKS || models < MIN_MODELS || frame < self.next_frame {
            return false;
        }
        let startup = self.checks < STARTUP_CHECKS;
        let growing = models.saturating_sub(self.last_count) >= 256;
        let settled = frame.saturating_sub(last_publish) >= FRAME_SPACING;
        if startup && !growing && !settled && frame < self.next_frame.saturating_add(FRAME_SPACING) {
            return false;
        }
        self.checks += 1;
        self.last_count = models;
        let spacing = if self.checks < STARTUP_CHECKS { FRAME_SPACING } else { LIVE_FRAME_SPACING };
        self.next_frame = frame.saturating_add(spacing);
        true
    }
}

struct Ledger {
    generation: u64,
    allocation_epochs: AllocationEpochs,
    bindings: Bindings<ID3D12Resource>,
    copy_origins: HashMap<u64, CopyOrigin>,
    build_origins: HashMap<u64, BuildEvidence>,
}

#[derive(Clone, Copy)]
pub(super) enum BuildEvidence {
    RecordingBatchFull,
    BuildBudgetSpent,
    CompactionBusy,
    RegistryFull,
    GeometryRejected,
    RecordFailed,
    Submitted,
}

impl Ledger {
    fn note_build(&mut self, at: u64, evidence: BuildEvidence) {
        if self.build_origins.len() < MAX_BUILD_ORIGINS || self.build_origins.contains_key(&at) {
            self.build_origins.insert(at, evidence);
        }
    }

    fn forget_range(&mut self, at: u64, bytes: u64) {
        let before = self.bindings.len();
        self.bindings.forget_range(at, bytes);
        if before != self.bindings.len() {
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

#[derive(Clone, Copy)]
struct CopyOrigin {
    source: u64,
    aliased: bool,
    source_build: Option<BuildEvidence>,
}

static LEDGER: LazyLock<Mutex<Ledger>> =
    LazyLock::new(|| Mutex::new(Ledger {
        generation: 0, allocation_epochs: AllocationEpochs::default(),
        bindings: Bindings::new(), copy_origins: HashMap::new(),
        build_origins: HashMap::new(),
    }));

fn ledger() -> std::sync::MutexGuard<'static, Ledger> {
    LEDGER.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("VICTORY_BVH_NATIVE_SCENE").is_some_and(|v| v == "1"))
}

pub(super) fn allocation_epoch() -> u64 {
    ledger().allocation_epochs.capture()
}

/// Retire the guest mapping immediately. An already recorded GPU consumer
/// keeps its own references to the native structures until its fence.
pub(crate) fn retire_guest_memory(at: u64, bytes: u64) {
    let range = at.max(1 << 32)..at.saturating_add(bytes).min(1 << 40);
    if range.is_empty() {
        return;
    }
    let mut state = ledger();
    let before = state.bindings.len();
    state.forget_range(range.start, range.end - range.start);
    state.allocation_epochs.changed(range);
    let retired = before - state.bindings.len();
    if retired != 0 {
        static RETIRED: AtomicU32 = AtomicU32::new(0);
        let previous = RETIRED.fetch_add(retired as u32, Relaxed);
        if previous == 0 || previous / 128 < (previous + retired as u32) / 128 {
            tracing::info!(total = previous + retired as u32, "bvh native bindings retired with guest allocations");
        }
    }
}

fn tracks_copy(to: u64, from: u64, bytes: u64) -> bool {
    enabled() && bytes != 0 && (to >= 1 << 32 || from >= 1 << 32)
}

fn copy_binding(to: u64, from: u64, bytes: u64, epoch: Option<u64>) -> bool {
    let mut state = ledger();
    if let Some(epoch) = epoch {
        if !state.allocation_epochs.still_owned(epoch, to, bytes) {
            return false;
        }
        if !state.allocation_epochs.still_owned(epoch, from, bytes) {
            state.forget_range(to, bytes);
            return false;
        }
    }
    let before = state.bindings.len();
    let copied = state.bindings.copy(to, from, bytes);
    if copied || before != state.bindings.len() {
        state.generation = state.generation.wrapping_add(1);
    }
    copied
}

pub(crate) fn copy(list: &HostList, to: u64, from: u64, bytes: u64) {
    if tracks_copy(to, from, bytes) {
        let epoch = allocation_epoch();
        list.defer_host(move || { copy_binding(to, from, bytes, Some(epoch)); });
    }
}

/// CopyMemoryToMemoryX records either an ordered GPU copy or a CPU
/// callback. The CPU case calls this only after it actually copied bytes.
pub(crate) fn copy_addresses(list: Option<&HostList>, to: u64, from: u64, bytes: u64) {
    if !tracks_copy(to, from, bytes) {
        return;
    }
    let epoch = list.map(|_| allocation_epoch());
    let update = move || {
        static COPIES: AtomicU32 = AtomicU32::new(0);
        static ALIASES: AtomicU32 = AtomicU32::new(0);
        let aliased = copy_binding(to, from, bytes, epoch);
        let copies = COPIES.fetch_add(1, Relaxed) + 1;
        let aliases = if aliased { ALIASES.fetch_add(1, Relaxed) + 1 } else { ALIASES.load(Relaxed) };
        if copies.is_power_of_two() || (aliased && aliases.is_power_of_two()) {
            tracing::info!(copies, aliases, "bvh native address copies");
        }
    };
    if let Some(list) = list {
        list.defer_host(update);
    } else {
        update();
    }
}

pub(crate) struct CompactCheck {
    destination: u64,
    flight: Arc<Mutex<Flight<CompactPending>>>,
}

fn compact_readback(list: &HostList, checks: &[CompactCheck]) -> Option<crate::texback::ReadBack> {
    let host = host()?;
    let heap = private_view_heap()?;
    static KERNEL: OnceLock<Option<PagedDecoder>> = OnceLock::new();
    let kernel = KERNEL.get_or_init(|| {
        let source = concat!("#define DXR_INSTANCE_PAGED 1\n#define DXR_HEADER_CENSUS 1\n", include_str!("rebind_instances.hlsl"));
        match crate::hlsl::dxc_compile_for("bvh compact extent after copy", source, "inspect_compact", "cs_6_6")
            .and_then(|code| PagedDecoder::new(&host.device, &code))
        {
            Ok(kernel) => Some(kernel),
            Err(error) => {
                tracing::warn!(%error, "bvh copy extent pipeline unavailable");
                None
            }
        }
    }).as_ref()?;
    let ranges: Vec<_> = checks.iter().map(|check| (check.destination, 64)).collect();
    let memory = crate::memory::ready(
        list, heap, crate::memory::Sources::Ranges(&ranges), &[], &[], crate::memory::Use::Reads, None,
    )?;
    let (addresses, mapped) = list.upload(host, checks.len() as u64 * 8)?;
    let bytes = 16 + checks.len() as u64 * 16;
    let status = host.uav_buffer(bytes)?;
    let back = crate::texback::take_read_back(host, bytes)?;
    let words = [
        checks.len() as u32, 0, 0, 0,
        memory.base, memory.copy_count, victory_shader::emit::MEMORY_PAGES, 0,
    ];
    let l = &list.list;
    let common = D3D12_RESOURCE_STATE_COMMON;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    // SAFETY: all original copies precede this batch in the same list.
    // The upload has eight bytes for each address. The shader validates
    // page reads and fills the entire status buffer before it is copied.
    unsafe {
        for (i, check) in checks.iter().enumerate() {
            mapped.add(i * 8).cast::<u64>().write_unaligned(check.destination);
        }
        l.ResourceBarrier(&[crate::indirect::uav_barrier(), transition(&status, common, uav)]);
        l.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
        l.SetComputeRootSignature(&kernel.root);
        l.SetPipelineState(&kernel.pipeline);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, memory.directory);
        l.SetComputeRootShaderResourceView(2, addresses.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(3, status.GetGPUVirtualAddress());
        l.Dispatch(words[0].div_ceil(64), 1, 1);
        l.ResourceBarrier(&[transition(&status, uav, source)]);
        l.CopyBufferRegion(back.resource(), 0, &status, 0, bytes);
        l.ResourceBarrier(&[transition(&status, source, common)]);
    }
    list.keep(&status);
    list.keep(&heap.heap);
    Some(back)
}

pub(crate) fn flush_compact_checks(list: &HostList, checks: Vec<CompactCheck>) {
    let Some(back) = compact_readback(list, &checks) else {
        for check in checks {
            *check.flight.lock().unwrap_or_else(|e| e.into_inner()) = Flight::Used;
        }
        return;
    };
    let count = checks.len();
    tracing::info!(count, "bvh compact extent batch recorded");
    list.defer_bvh_requests(back, 0, count * 2, move |_, _, _, _, words| {
        for (check, data) in checks.iter().zip(words.chunks_exact(2)) {
            let kind = data[0] as u32;
            let bytes = (data[0] >> 32) as u32;
            let details = data[1];
            let phase = std::mem::replace(&mut *check.flight.lock().unwrap_or_else(|e| e.into_inner()), Flight::Used);
            let had_ticket = matches!(&phase, Flight::Sent(Some(_)));
            let mut confirmed = false;
            let mut narrowed = false;
            if let Flight::Sent(Some(ticket)) = phase {
                let mut state = ledger();
                let checked_bytes = if kind == 3 { u64::from(bytes) } else { 0 };
                narrowed = state.bindings.compact_extent_narrowed(check.destination, &ticket);
                confirmed = state.bindings.confirm_compact_extent(check.destination, &ticket, checked_bytes);
                if confirmed {
                    state.generation = state.generation.wrapping_add(1);
                }
            }
            tracing::info!(kind, bytes, reason = details as u32, updateable = (details >> 32) != 0,
                had_ticket, narrowed, confirmed, "bvh compact destination read after copy");
        }
    });
}

/// Track clone and compaction only in the private native scene. An unknown
/// compacted extent remains provisional and blocks full-scene acceptance.
pub(super) fn record_structure_copy(this: crate::object::This, to: u64, from: u64, mode: u32) {
    let valid = |at: u64| (1 << 32..1 << 40).contains(&at) && at.is_multiple_of(256);
    if !enabled() || mode > 1 || to == from || !valid(to) || !valid(from) {
        return;
    }
    let epoch = allocation_epoch();
    crate::list::external(this, Box::new(move |list, _| {
        const MAX_CHECKS: u32 = 1024;
        static ATTEMPTS: AtomicU32 = AtomicU32::new(0);
        let submitted_proof = if mode == 1
            && ATTEMPTS.fetch_update(Relaxed, Relaxed, |n| (n < MAX_CHECKS).then_some(n + 1)).is_ok()
        {
            let flight = Arc::new(Mutex::new(Flight::Unsent));
            list.check_bvh_compact_at_close(CompactCheck { destination: to, flight: flight.clone() });
            Some(flight)
        } else {
            None
        };
        list.defer_host(move || {
            static COPIES: AtomicU32 = AtomicU32::new(0);
            static MAPPED_SOURCES: AtomicU32 = AtomicU32::new(0);
            let mut flight = submitted_proof.as_ref().map(|p| p.lock().unwrap_or_else(|e| e.into_inner()));
            let first = flight.as_deref_mut().is_some_and(|phase| {
                matches!(std::mem::replace(phase, Flight::Used), Flight::Unsent)
            });
            let (aliased, missing_source, unique) = {
                let mut state = ledger();
                let span = state.bindings.span(from).unwrap_or(Extent::AddressOnly.bytes());
                if !state.allocation_epochs.still_owned(epoch, to, span) {
                    return;
                }
                if !state.allocation_epochs.still_owned(epoch, from, span) {
                    state.forget_range(to, span);
                    return;
                }
                let missing_source = !state.bindings.contains(from);
                let before = state.bindings.len();
                let aliased = state.bindings.copy_structure(to, from, mode == 1, MAX_BINDINGS);
                if aliased && first
                    && let Some(phase) = flight.as_deref_mut()
                {
                    *phase = Flight::Sent(state.bindings.prepare_compact_extent(to, from));
                }
                if state.copy_origins.len() < MAX_COPY_DESTINATIONS || state.copy_origins.contains_key(&to) {
                    let source_build = state.build_origins.get(&from).copied();
                    state.copy_origins.insert(to, CopyOrigin { source: from, aliased, source_build });
                }
                if aliased || before != state.bindings.len() {
                    state.generation = state.generation.wrapping_add(1);
                }
                (aliased, missing_source, state.copy_origins.len())
            };
            if missing_source {
                let frame = crate::frame::current();
                let mut queue = REBUILDS.lock().unwrap_or_else(|e| e.into_inner());
                if queue.wants(frame, to) {
                    queue.remember(frame, &[from]);
                }
            }
            let copies = COPIES.fetch_add(1, Relaxed) + 1;
            let mapped_sources = if aliased { MAPPED_SOURCES.fetch_add(1, Relaxed) + 1 }
                else { MAPPED_SOURCES.load(Relaxed) };
            if copies.is_power_of_two() || (aliased && mapped_sources.is_power_of_two()) {
                tracing::info!(copies, mapped_sources, unique, "bvh builder structure copies");
            }
        });
        false
    }));
}

pub(super) fn forget(list: &HostList, at: u64, bytes: u64) {
    forget_with_evidence(list, at, bytes, None);
}

pub(super) fn forget_bottom(list: &HostList, at: u64, bytes: u64, evidence: BuildEvidence) {
    forget_with_evidence(list, at, bytes, Some(evidence));
}

fn forget_with_evidence(list: &HostList, at: u64, bytes: u64, evidence: Option<BuildEvidence>) {
    let epoch = allocation_epoch();
    list.defer_host(move || {
        let mut state = ledger();
        if !state.allocation_epochs.still_owned(epoch, at, bytes) {
            return;
        }
        if let Some(evidence) = evidence {
            state.note_build(at, evidence);
        }
        state.forget_range(at, bytes);
    });
}

enum Flight<T> {
    Unsent,
    Sent(Option<T>),
    Used,
}

/// Each recording owns one proof. If the same recording runs again, a
/// readback cannot identify which submission produced the bytes.
pub(super) fn prepare_bottom(
    list: &HostList, at: u64, extent: Extent, epoch: u64, resource: ID3D12Resource,
) -> impl Fn(u32, u32, u64) + Send + Sync + 'static {
    let bytes = extent.bytes();
    let flight = Arc::new(Mutex::new(Flight::<Pending<ID3D12Resource>>::Unsent));
    let sent = flight.clone();
    list.defer_host(move || {
        let mut phase = sent.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = ledger();
        if !state.allocation_epochs.still_owned(epoch, at, bytes) {
            *phase = Flight::Used;
            return;
        }
        state.bindings.forget_range(at, bytes);
        state.generation = state.generation.wrapping_add(1);
        let prior = std::mem::replace(&mut *phase, Flight::Used);
        if matches!(prior, Flight::Unsent) && state.bindings.len() < MAX_BINDINGS {
            let pending = state.bindings.reserve(at, extent);
            state.note_build(at, if pending.is_some() { BuildEvidence::Submitted } else { BuildEvidence::RecordFailed });
            *phase = Flight::Sent(pending);
        } else {
            state.note_build(at, if matches!(prior, Flight::Unsent) { BuildEvidence::RegistryFull } else { BuildEvidence::RecordFailed });
        }
    });
    move |status, guest_bytes, native_bytes| {
        let phase = std::mem::replace(&mut *flight.lock().unwrap_or_else(|e| e.into_inner()), Flight::Used);
        if status == 0 && native_bytes != 0 && let Flight::Sent(Some(ticket)) = phase {
            if let Extent::CopyBound(answer) = extent
                && u64::from(guest_bytes) > answer
            {
                // A contradicting header also disqualifies early copies
                // that are waiting on this producer's result.
                return;
            }
            let mut state = ledger();
            if guest_bytes != 0 {
                state.bindings.confirm_extent(at, &ticket, u64::from(guest_bytes));
            }
            if ticket.publish(resource.clone()) {
                state.generation = state.generation.wrapping_add(1);
                LAST_PUBLISHED.store(crate::frame::current(), Relaxed);
                let published = PUBLISHED.fetch_add(1, Relaxed) + 1;
                if published == 1 || published.is_multiple_of(64) {
                    tracing::info!(published, exact_ranges = state.bindings.exact_len(), "bvh native models published");
                }
            }
        }
    }
}

pub(super) fn view_heap(state: &crate::draw::State) -> Option<&crate::descriptor::host::HostHeap> {
    state.view_heap().or_else(|| private_view_heap())
}

fn private_view_heap() -> Option<&'static crate::descriptor::host::HostHeap> {
    use crate::descriptor::host::HostHeap;
    static HEAP: OnceLock<Option<HostHeap>> = OnceLock::new();
    HEAP.get_or_init(HostHeap::for_dxr_probe).as_ref()
}

fn instance_range(input: Inputs) -> Option<(u64, u64)> {
    let bytes = u64::from(input.count) * 64;
    let end = input.descs.checked_add(bytes)?;
    (input.top && !input.pointers && (1..=MAX_INSTANCES).contains(&input.count)
        && input.descs >= 1 << 32 && end <= 1 << 40 && input.descs.is_multiple_of(16))
        .then_some((input.descs, bytes))
}

pub(super) fn record(list: &HostList, state: &crate::draw::State, input: Inputs) -> bool {
    let Some(range) = instance_range(input) else { return false };
    let models = PUBLISHED.load(Relaxed);
    if models < MIN_MODELS {
        return false;
    }
    if !CADENCE.lock().unwrap_or_else(|e| e.into_inner()).allow(
        crate::frame::current(), models, LAST_PUBLISHED.load(Relaxed),
    ) {
        return false;
    }
    let (generation, exact_ranges, entries) = {
        let state = ledger();
        let entries = state.bindings.snapshot_with_proof();
        if entries.is_empty() {
            return false;
        }
        (state.generation, state.bindings.exact_len(), entries)
    };
    match record_scene(list, state, input, range, generation, exact_ranges, entries) {
        Some(()) => true,
        None => {
            tracing::info!("bvh native scene could not prepare GPU resources");
            false
        }
    }
}

fn record_scene(
    list: &HostList, state: &crate::draw::State, input: Inputs, range: (u64, u64),
    generation: u64, exact_ranges: usize, entries: Vec<(u64, ID3D12Resource, bool)>,
) -> Option<()> {
    let heap = view_heap(state)?;
    let host = host()?;
    let device = host.device.cast::<ID3D12Device5>().ok()?;
    let native_list = list.list.cast::<ID3D12GraphicsCommandList4>().ok()?;
    static REBINDER: OnceLock<Option<InstanceRebinder>> = OnceLock::new();
    let kernel = REBINDER.get_or_init(|| {
        let shader = concat!(
            "#define DXR_INSTANCE_PAGED 1\n#define DXR_HEADER_CENSUS 1\n",
            include_str!("rebind_instances.hlsl"),
        );
        match crate::hlsl::dxc_compile_for("bvh paged scene instances", shader, "main", "cs_6_6")
            .and_then(|code| InstanceRebinder::new(&host.device, &code))
        {
            Ok(pipeline) => Some(pipeline),
            Err(error) => {
                tracing::warn!(%error, "bvh native scene pipeline unavailable");
                None
            }
        }
    }).as_ref()?;
    let (mapping, mapped) = list.upload(host, entries.len() as u64 * 16)?;
    let usage_words = entries.len().div_ceil(64);
    let usage_bytes = (usage_words * 8) as u64;
    let status_bytes = 48 + usage_bytes;
    let (zero, clear) = list.upload(host, status_bytes)?;
    let output = host.uav_buffer(range.1)?;
    let status = host.uav_buffer(status_bytes)?;
    let request_capacity = REQUESTS_PER_SCENE.min(input.count as usize);
    let request_bytes = request_capacity as u64 * 8;
    let requests = host.uav_buffer(request_bytes)?;
    let back = crate::texback::take_read_back(host, 16 + request_bytes + usage_bytes)?;
    let header_back = crate::texback::take_read_back(host, 16)?;
    let header_reasons_back = crate::texback::take_read_back(host, 16)?;
    let mut read_ranges = Vec::with_capacity(entries.len() + 1);
    read_ranges.push(range);
    read_ranges.extend(entries.iter().filter(|(_, _, exact)| !exact).map(|(guest, _, _)| (*guest, 64)));
    let memory = crate::memory::ready(
        list, heap, crate::memory::Sources::Ranges(&read_ranges), &[], &[], crate::memory::Use::Reads, None,
    )?;
    let words = [
        input.count, entries.len() as u32, range.0 as u32, (range.0 >> 32) as u32,
        memory.base, memory.copy_count, victory_shader::emit::MEMORY_PAGES,
        request_capacity as u32,
    ];
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let common = D3D12_RESOURCE_STATE_COMMON;
    let dst = D3D12_RESOURCE_STATE_COPY_DEST;
    let src = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let shader_read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let l = &list.list;
    // SAFETY: these are private resources retained by this recording.
    // The kernel only passes validated resident BLAS addresses or NULL
    // (inactive instances) to the private build.
    unsafe {
        for (i, (guest, blas, exact)) in entries.iter().enumerate() {
            let address = blas.GetGPUVirtualAddress() | u64::from(!exact);
            mapped.add(i * 16).cast::<[u64; 2]>().write_unaligned([*guest, address]);
            list.keep(blas);
        }
        clear.write_bytes(0, status_bytes as usize);
        l.ResourceBarrier(&[
            crate::indirect::uav_barrier(), transition(&status, common, dst), transition(&output, common, uav),
            transition(&requests, common, uav),
        ]);
        l.CopyBufferRegion(&status, 0, &zero, 0, status_bytes);
        l.ResourceBarrier(&[transition(&status, dst, uav)]);
        let rebind_time = crate::cardmeter::begin_named(l, "native RT instance rebind and header check");
        kernel.record_paged(l, &heap.heap, &words, [
            memory.directory, mapping.GetGPUVirtualAddress(), output.GetGPUVirtualAddress(),
            status.GetGPUVirtualAddress(), requests.GetGPUVirtualAddress(),
        ]);
        crate::cardmeter::end(l, rebind_time);
        l.ResourceBarrier(&[transition(&output, uav, shader_read)]);
        let build_time = crate::cardmeter::begin_named(l, "native RT TLAS build");
        match TopLevel::record(&device, &native_list, output.GetGPUVirtualAddress(), input.count, status.GetGPUVirtualAddress() + 8) {
            Ok(scene) => {
                list.keep(&scene.structure);
                list.keep(&scene.scratch);
            }
            Err(error) => tracing::info!(%error, "bvh native scene build unavailable"),
        }
        crate::cardmeter::end(l, build_time);
        l.ResourceBarrier(&[transition(&status, uav, src), transition(&requests, uav, src)]);
        l.CopyBufferRegion(back.resource(), 0, &status, 0, 16);
        l.CopyBufferRegion(back.resource(), 16, &requests, 0, request_bytes);
        l.CopyBufferRegion(back.resource(), 16 + request_bytes, &status, 48, usage_bytes);
        l.CopyBufferRegion(header_back.resource(), 0, &status, 16, 16);
        l.CopyBufferRegion(header_reasons_back.resource(), 0, &status, 32, 16);
        l.ResourceBarrier(&[transition(&status, src, common), transition(&requests, src, common), transition(&output, shader_read, common)]);
    }
    list.keep(&heap.heap);
    list.keep(&output);
    list.keep(&status);
    list.keep(&requests);
    // A change between recording and submission only matters if the GPU
    // read an instance that used the changed slot. Keep both bitsets in
    // the mapping's recorded order.
    let issued = Arc::new(AtomicU8::new(0));
    let changed_slots = Arc::new(OnceLock::new());
    let mapped_models = entries.len();
    let submit = issued.clone();
    let changed_at_submit = changed_slots.clone();
    list.defer_host(move || {
        if submit.compare_exchange(0, 1, AcqRel, Acquire).is_err() {
            submit.store(2, Release);
            return;
        }
        let mut changed = vec![0u64; usage_words];
        let state = ledger();
        if state.generation != generation {
            for (slot, entry) in entries.iter().enumerate() {
                if !state.bindings.still_current(std::slice::from_ref(entry)) {
                    changed[slot / 64] |= 1 << (slot % 64);
                }
            }
        }
        let _ = changed_at_submit.set(changed);
    });
    let header_counts = Arc::new(OnceLock::new());
    let counts = header_counts.clone();
    list.defer_bvh_status(header_back, move |unavailable, invalid, classified| {
        let _ = counts.set((unavailable, invalid, classified as u32, (classified >> 32) as u32));
    });
    let header_reasons = Arc::new(OnceLock::new());
    let reasons = header_reasons.clone();
    list.defer_bvh_status(header_reasons_back, move |a, b, c| {
        let _ = reasons.set([a, b, c as u32, (c >> 32) as u32]);
    });
    list.defer_bvh_requests(back, request_capacity, usage_words, move |missing, counters, native_bytes, requests, used| {
        let changed = changed_slots.get();
        let used_changes = changed.and_then(|changed| used_slot_changes(changed, used));
        let stale = issued.swap(2, AcqRel) != 1 || used_changes != Some(0);
        let used_models: u32 = used.iter().map(|word| word.count_ones()).sum();
        let changed_models: u32 = changed.map_or(0, |words| words.iter().map(|word| word.count_ones()).sum());
        let instances = input.count;
        let matched = counters & 0xffff;
        let unverified = counters >> 16;
        let complete = !stale && missing == 0 && matched > 0 && native_bytes != 0 && unverified == 0;
        let (sampled, sampled_copy_destination, sampled_copy_aliased, mut rebuild_sources, source_builds, history_at_capacity) = {
            let state = ledger();
            let sampled = state.bindings.classify_missing(requests);
            let missing: HashSet<_> = requests.iter().copied()
                .filter(|&at| !state.bindings.contains(at)).collect();
            let origins: Vec<_> = missing.iter().filter_map(|at| state.copy_origins.get(at)).collect();
            let aliased = origins.iter().filter(|origin| origin.aliased).count();
            let sources: BTreeSet<_> = origins.iter().filter(|origin| !origin.aliased && !state.bindings.contains(origin.source))
                .map(|origin| origin.source).collect();
            let mut counts = [0; 8];
            for origin in origins.iter().filter(|origin| !origin.aliased) {
                let column = match origin.source_build {
                    None => 0,
                    Some(BuildEvidence::RecordingBatchFull) => 1,
                    Some(BuildEvidence::BuildBudgetSpent) => 2,
                    Some(BuildEvidence::CompactionBusy) => 3,
                    Some(BuildEvidence::RegistryFull) => 4,
                    Some(BuildEvidence::GeometryRejected) => 5,
                    Some(BuildEvidence::RecordFailed) => 6,
                    Some(BuildEvidence::Submitted) => 7,
                };
                counts[column] += 1;
            }
            (sampled, origins.len(), aliased, sources.into_iter().collect::<Vec<_>>(), counts,
                state.build_origins.len() == MAX_BUILD_ORIGINS)
        };
        let sampled_copy_sources_missing = rebuild_sources.len();
        if matched > 0 && !requests.is_empty() {
            // A later rebuild can help only a fresh copy. Never backfill an
            // old destination from whatever happens to be at the source now.
            rebuild_sources.extend_from_slice(requests);
            REBUILDS.lock().unwrap_or_else(|e| e.into_inner()).remember(crate::frame::current(), &rebuild_sources);
        }
        let &(header_unavailable, header_invalid, header_packed, expanded) =
            header_counts.get().unwrap_or(&(0, 0, 0, 0));
        let (header_expanded, header_live_updateable) = (expanded & 0xffff, expanded >> 16);
        let [a, b, c, d] = header_reasons.get().copied().unwrap_or([0; 4]);
        let (header_zero, header_other_type) = (a & 0xffff, a >> 16);
        let (header_size, header_updatable) = (b & 0xffff, b >> 16);
        let (header_compressed, header_kdop) = (c & 0xffff, c >> 16);
        let (header_remap, header_layout) = (d & 0xffff, d >> 16);
        tracing::info!(instances, matched, missing, unverified, stale, native_bytes, complete, mapped_models, exact_ranges,
            used_models, changed_models, used_changes = used_changes.unwrap_or(u32::MAX),
            header_unavailable, header_invalid, header_packed, header_expanded, header_live_updateable,
            header_zero, header_other_type, header_size, header_updatable, header_compressed, header_kdop, header_remap, header_layout,
            sampled_ready = sampled.ready, sampled_pending = sampled.pending,
            sampled_interior = sampled.interior, sampled_absent = sampled.absent, sampled_copy_destination,
            sampled_copy_aliased, sampled_copy_sources_missing,
            source_unseen = source_builds[0], source_limited = source_builds[1..5].iter().sum::<usize>(),
            source_batch_full = source_builds[1], source_budget_spent = source_builds[2],
            source_compaction_busy = source_builds[3], source_registry_full = source_builds[4],
            source_geometry_rejected = source_builds[5], source_record_failed = source_builds[6],
            source_submitted = source_builds[7], history_at_capacity,
            "bvh native scene checked");
    });
    Some(())
}

fn used_slot_changes(changed: &[u64], used: &[u64]) -> Option<u32> {
    (changed.len() == used.len()).then(|| changed.iter().zip(used).map(|(a, b)| (a & b).count_ones()).sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changed_slots_read_by_the_gpu_make_a_snapshot_stale() {
        assert_eq!(used_slot_changes(&[0b1000, 0b0010], &[0b0011, 0b0100]), Some(0));
        assert_eq!(used_slot_changes(&[0b1000, 0b0010], &[0b1011, 0b0110]), Some(2));
        assert_eq!(used_slot_changes(&[0, 0], &[0]), None);
    }

    #[test]
    fn only_bounded_contiguous_gpu_instance_arrays_are_read() {
        let valid = Inputs { top: true, flags: 0, count: 5, pointers: false, descs: 0x1_0000_ffd0 };
        assert_eq!(instance_range(valid), Some((valid.descs, 320)));
        assert!(instance_range(Inputs { pointers: true, ..valid }).is_none());
        assert!(instance_range(Inputs { descs: (1 << 40) - 32, ..valid }).is_none());
        assert!(instance_range(Inputs { count: MAX_INSTANCES + 1, ..valid }).is_none());
    }

    #[test]
    fn scene_checks_continue_at_a_bounded_rate_during_live_builds() {
        let mut cadence = SceneCadence { checks: 0, last_count: 0, next_frame: 0 };
        assert!(!cadence.allow(100, MIN_MODELS - 1, 100));
        assert!(cadence.allow(100, MIN_MODELS, 100));
        assert!(!cadence.allow(101, MIN_MODELS + 256, 101));
        let mut frame = 100 + FRAME_SPACING * 2;
        assert!(cadence.allow(frame, MIN_MODELS, frame));
        for i in 2..STARTUP_CHECKS {
            frame += FRAME_SPACING;
            assert!(cadence.allow(frame, MIN_MODELS + i * 256, frame));
        }
        let models = MIN_MODELS + STARTUP_CHECKS * 256;
        for _ in STARTUP_CHECKS..MAX_CHECKS {
            assert!(!cadence.allow(frame + FRAME_SPACING, models, frame));
            frame += LIVE_FRAME_SPACING;
            assert!(cadence.allow(frame, models, frame));
        }
        assert!(!cadence.allow(frame + LIVE_FRAME_SPACING, models, frame));
    }

    #[test]
    fn missing_references_only_rebuild_once_and_expire() {
        let mut requests = RebuildQueue::default();
        let first = 0x1_0000_0100;
        let second = first + 256;
        requests.remember(100, &[first, first, second, 0]);
        assert_eq!(requests.requested.len(), 2);
        assert!(requests.take(101, first));
        assert!(!requests.take(101, first));
        assert!(!requests.take(101 + REQUEST_LIFETIME, second));
    }

    #[test]
    fn host_list_publishes_the_native_resource_only_after_readback() {
        if std::env::var_os("VICTORY_TEST_BVH_DXC").is_none() {
            return;
        }
        assert_native_publication(0x1_2000_0000, false);
    }

    #[test]
    fn gpu_readback_does_not_publish_a_recording_after_address_retirement() {
        if std::env::var_os("VICTORY_TEST_BVH_DXC").is_none() {
            return;
        }
        assert_native_publication(0x1_2001_0000, true);
    }

    fn assert_native_publication(guest: u64, retire: bool) {
        let host = host().expect("D3D12");
        let list = host.new_list().expect("command list");
        let resource = host.uav_buffer(256).expect("identity of synthetic native buffer");
        let publish = prepare_bottom(&list, guest, Extent::Confirmed(256), allocation_epoch(), resource.clone());
        let back = crate::texback::take_read_back(host, 16).expect("status readback");
        let (upload, mapped) = list.upload(host, 16).expect("status upload");
        // SAFETY: the two resources are both retained by the recorded list.
        // Sixteen synthetic bytes represent a successful build.
        unsafe {
            mapped.cast::<[u64; 2]>().write_unaligned([0, 256]);
            list.list.CopyBufferRegion(back.resource(), 0, &upload, 0, 16);
        }
        list.defer_bvh_status(back, publish);
        if retire {
            retire_guest_memory(guest, 256);
        }
        assert!(ledger().bindings.snapshot().iter().all(|(address, _)| *address != guest));
        list.close();
        host.execute_sync_internal(&list);
        let mut state = ledger();
        let found = state.bindings.snapshot();
        assert_eq!(found.iter().any(|(address, native)| *address == guest && *native == resource), !retire);
        state.bindings.forget_range(guest, 256);
    }
}
