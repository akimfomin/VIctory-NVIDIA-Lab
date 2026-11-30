//! Shadow the game's scene builds and verify the native result. The live
//! renderer keeps its original structures until the shadow covers the
//! entire pass and the native shader binding is available.

use super::instance_commands::InstanceRebinder;
use super::native_bindings::{Bindings, Extent, Pending};
use super::native_tlas::TopLevel;
use super::Inputs;
use crate::host::{HostList, host, transition};
use std::collections::{HashMap, HashSet};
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
    bindings: Bindings<ID3D12Resource>,
    copy_destinations: HashSet<u64>,
}

static LEDGER: LazyLock<Mutex<Ledger>> =
    LazyLock::new(|| Mutex::new(Ledger {
        generation: 0, bindings: Bindings::new(), copy_destinations: HashSet::new(),
    }));

fn ledger() -> std::sync::MutexGuard<'static, Ledger> {
    LEDGER.lock().unwrap_or_else(|error| error.into_inner())
}

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("VICTORY_BVH_NATIVE_SCENE").is_some_and(|v| v == "1"))
}

fn tracks_copy(to: u64, from: u64, bytes: u64) -> bool {
    enabled() && bytes != 0 && (to >= 1 << 32 || from >= 1 << 32)
}

fn copy_binding(to: u64, from: u64, bytes: u64) -> bool {
    let mut state = ledger();
    let before = state.bindings.len();
    let copied = state.bindings.copy(to, from, bytes);
    if copied || before != state.bindings.len() {
        state.generation = state.generation.wrapping_add(1);
    }
    copied
}

pub(crate) fn copy(list: &HostList, to: u64, from: u64, bytes: u64) {
    if tracks_copy(to, from, bytes) {
        list.defer_host(move || { copy_binding(to, from, bytes); });
    }
}

/// CopyMemoryToMemoryX records either an ordered GPU copy or a CPU
/// callback. The CPU case calls this only after it actually copied bytes.
pub(crate) fn copy_addresses(list: Option<&HostList>, to: u64, from: u64, bytes: u64) {
    if !tracks_copy(to, from, bytes) {
        return;
    }
    let update = move || {
        static COPIES: AtomicU32 = AtomicU32::new(0);
        static ALIASES: AtomicU32 = AtomicU32::new(0);
        let aliased = copy_binding(to, from, bytes);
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

/// Track clone and compaction only in the private native scene. An unknown
/// compacted extent remains provisional and blocks full-scene acceptance.
pub(super) fn record_structure_copy(this: crate::object::This, to: u64, from: u64, mode: u32) {
    let valid = |at: u64| (1 << 32..1 << 40).contains(&at) && at.is_multiple_of(256);
    if mode > 1 || to == from || !valid(to) || !valid(from) {
        return;
    }
    crate::list::external(this, Box::new(move |list, _| {
        list.defer_host(move || {
            static COPIES: AtomicU32 = AtomicU32::new(0);
            static MAPPED_SOURCES: AtomicU32 = AtomicU32::new(0);
            let (aliased, unique) = {
                let mut state = ledger();
                if state.copy_destinations.len() < MAX_COPY_DESTINATIONS {
                    state.copy_destinations.insert(to);
                }
                let before = state.bindings.len();
                let aliased = state.bindings.copy_structure(to, from, mode == 1, MAX_BINDINGS);
                if aliased || before != state.bindings.len() {
                    state.generation = state.generation.wrapping_add(1);
                }
                (aliased, state.copy_destinations.len())
            };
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
    list.defer_host(move || {
        let mut state = ledger();
        let before = state.bindings.len();
        state.bindings.forget_range(at, bytes);
        if before != state.bindings.len() {
            state.generation = state.generation.wrapping_add(1);
        }
    });
}

enum Flight {
    Unsent,
    Sent(Option<Pending<ID3D12Resource>>),
    Used,
}

/// Each recording owns one proof. If the same recording runs again, a
/// readback cannot identify which submission produced the bytes.
pub(super) fn prepare_bottom(
    list: &HostList, at: u64, extent: Extent, resource: ID3D12Resource,
) -> impl Fn(u32, u32, u64) + Send + Sync + 'static {
    let bytes = extent.bytes();
    let flight = Arc::new(Mutex::new(Flight::Unsent));
    let sent = flight.clone();
    list.defer_host(move || {
        let mut phase = sent.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = ledger();
        state.bindings.forget_range(at, bytes);
        state.generation = state.generation.wrapping_add(1);
        let prior = std::mem::replace(&mut *phase, Flight::Used);
        if matches!(prior, Flight::Unsent) && state.bindings.len() < MAX_BINDINGS {
            let pending = state.bindings.reserve(at, extent);
            *phase = Flight::Sent(pending);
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
    use crate::descriptor::host::HostHeap;
    static HEAP: OnceLock<Option<HostHeap>> = OnceLock::new();
    state.view_heap().or_else(|| HEAP.get_or_init(HostHeap::for_dxr_probe).as_ref())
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
        let shader = concat!("#define DXR_INSTANCE_PAGED 1\n", include_str!("rebind_instances.hlsl"));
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
    let (zero, clear) = list.upload(host, 16)?;
    let output = host.uav_buffer(range.1)?;
    let status = host.uav_buffer(16)?;
    let request_capacity = REQUESTS_PER_SCENE.min(input.count as usize);
    let request_bytes = request_capacity as u64 * 8;
    let requests = host.uav_buffer(request_bytes)?;
    let back = crate::texback::take_read_back(host, 16 + request_bytes)?;
    let memory = crate::memory::ready(
        list, heap, crate::memory::Sources::Ranges(&[range]), &[], &[], crate::memory::Use::Reads, None,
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
        clear.write_bytes(0, 16);
        l.ResourceBarrier(&[
            crate::indirect::uav_barrier(), transition(&status, common, dst), transition(&output, common, uav),
            transition(&requests, common, uav),
        ]);
        l.CopyBufferRegion(&status, 0, &zero, 0, 16);
        l.ResourceBarrier(&[transition(&status, dst, uav)]);
        kernel.record_paged(l, &heap.heap, &words, [
            memory.directory, mapping.GetGPUVirtualAddress(), output.GetGPUVirtualAddress(),
            status.GetGPUVirtualAddress(), requests.GetGPUVirtualAddress(),
        ]);
        l.ResourceBarrier(&[transition(&output, uav, shader_read)]);
        match TopLevel::record(&device, &native_list, output.GetGPUVirtualAddress(), input.count, status.GetGPUVirtualAddress() + 8) {
            Ok(scene) => {
                list.keep(&scene.structure);
                list.keep(&scene.scratch);
            }
            Err(error) => tracing::info!(%error, "bvh native scene build unavailable"),
        }
        l.ResourceBarrier(&[transition(&status, uav, src), transition(&requests, uav, src)]);
        l.CopyBufferRegion(back.resource(), 0, &status, 0, 16);
        l.CopyBufferRegion(back.resource(), 16, &requests, 0, request_bytes);
        l.ResourceBarrier(&[transition(&status, src, common), transition(&requests, src, common), transition(&output, shader_read, common)]);
    }
    list.keep(&heap.heap);
    list.keep(&output);
    list.keep(&status);
    list.keep(&requests);
    // A copy or new build may have replaced an address between recording
    // and submission. The diagnostic build remains private in that case.
    let issued = Arc::new(AtomicU8::new(0));
    let mapped_models = entries.len();
    let submit = issued.clone();
    list.defer_host(move || {
        let current = {
            let state = ledger();
            state.generation == generation || state.bindings.still_current(&entries)
        };
        let want = if current { 1 } else { 2 };
        if submit.compare_exchange(0, want, AcqRel, Acquire).is_err() {
            submit.store(2, Release);
        }
    });
    list.defer_bvh_requests(back, request_capacity, move |missing, counters, native_bytes, requests| {
        let stale = issued.swap(2, AcqRel) != 1;
        let instances = input.count;
        let matched = counters & 0xffff;
        let unverified = counters >> 16;
        let complete = !stale && missing == 0 && matched > 0 && native_bytes != 0 && unverified == 0;
        let (sampled, sampled_copy_destination) = {
            let state = ledger();
            let sampled = state.bindings.classify_missing(requests);
            let sampled_copy_destination = requests.iter().copied()
                .filter(|at| state.copy_destinations.contains(at) && !state.bindings.contains(*at))
                .collect::<HashSet<_>>().len();
            (sampled, sampled_copy_destination)
        };
        if matched > 0 && !requests.is_empty() {
            REBUILDS.lock().unwrap_or_else(|e| e.into_inner()).remember(crate::frame::current(), requests);
        }
        tracing::info!(instances, matched, missing, unverified, stale, native_bytes, complete, mapped_models, exact_ranges,
            sampled_ready = sampled.ready, sampled_pending = sampled.pending,
            sampled_interior = sampled.interior, sampled_absent = sampled.absent, sampled_copy_destination,
            "bvh native scene checked");
    });
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let host = host().expect("D3D12");
        let list = host.new_list().expect("command list");
        let guest = 0x1_2000_0000;
        let resource = host.uav_buffer(256).expect("identity of synthetic native buffer");
        let publish = prepare_bottom(&list, guest, Extent::Confirmed(256), resource.clone());
        let back = crate::texback::take_read_back(host, 16).expect("status readback");
        let (upload, mapped) = list.upload(host, 16).expect("status upload");
        // SAFETY: the two resources are both retained by the recorded list.
        // Sixteen synthetic bytes represent a successful build.
        unsafe {
            mapped.cast::<[u64; 2]>().write_unaligned([0, 256]);
            list.list.CopyBufferRegion(back.resource(), 0, &upload, 0, 16);
        }
        list.defer_bvh_status(back, publish);
        assert!(ledger().bindings.snapshot().iter().all(|(address, _)| *address != guest));
        list.close();
        host.execute_sync_internal(&list);
        let mut state = ledger();
        let found = state.bindings.snapshot();
        assert!(found.iter().any(|(address, native)| *address == guest && *native == resource));
        state.bindings.forget_range(guest, 256);
    }
}
