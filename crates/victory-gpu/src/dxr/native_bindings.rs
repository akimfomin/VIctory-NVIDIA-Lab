//! Published native structures keyed by the title's acceleration-structure
//! addresses. Mutations must be applied in observed GPU submission order.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, OnceLock, Weak};

/// Last changes of title allocation ownership. A command recorded before
/// a change cannot claim a binding in the memory that replaced it.
#[derive(Default)]
pub(super) struct AllocationEpochs {
    now: u64,
    discarded_through: u64,
    changed: VecDeque<(u64, std::ops::Range<u64>)>,
}

impl AllocationEpochs {
    const CAPACITY: usize = 4096;

    pub(super) fn capture(&self) -> u64 {
        self.now
    }

    pub(super) fn changed(&mut self, range: std::ops::Range<u64>) {
        if self.changed.len() == Self::CAPACITY
            && let Some((discarded, _)) = self.changed.pop_front()
        {
            self.discarded_through = discarded;
        }
        self.now += 1;
        self.changed.push_back((self.now, range));
    }

    pub(super) fn still_owned(&self, epoch: u64, address: u64, bytes: u64) -> bool {
        if epoch < self.discarded_through {
            return false;
        }
        let end = address.saturating_add(bytes);
        self.changed.iter().rev().take_while(|(at, _)| *at > epoch)
            .all(|(_, changed)| changed.end <= address || end <= changed.start)
    }
}

pub(super) struct Pending<Resource>(Weak<OnceLock<Resource>>);
pub(super) struct CompactPending(Weak<()>);

impl<Resource> Pending<Resource> {
    pub(super) fn publish(&self, native: Resource) -> bool {
        self.0.upgrade().is_some_and(|entry| entry.set(native).is_ok())
    }
}

struct Entry<Resource> {
    end: u64,
    confirmed_bytes: Option<u64>,
    copy_bound: Option<u64>,
    native: Arc<OnceLock<Resource>>,
    compact: Option<CompactExtent>,
}

struct CompactExtent {
    token: Arc<()>,
    narrowed: bool,
}

impl<Resource> Entry<Resource> {
    fn available(&self) -> bool {
        !self.compact.as_ref().is_some_and(|extent| extent.narrowed)
    }

    fn can_narrow(&self, guest: u64, overwritten_at: u64) -> bool {
        self.compact.is_some() && overwritten_at - guest >= 128
    }

    fn pending_extent(&self, pending: &CompactPending) -> Option<&CompactExtent> {
        self.compact.as_ref().filter(|extent| pending.0.ptr_eq(&Arc::downgrade(&extent.token)))
    }
}

#[derive(Clone, Copy)]
pub(super) enum Extent {
    AddressOnly,
    CopyBound(u64),
    Confirmed(u64),
}

impl Extent {
    pub(super) fn bytes(self) -> u64 {
        match self {
            Self::AddressOnly => 256,
            Self::CopyBound(bytes) | Self::Confirmed(bytes) => bytes,
        }
    }
}

pub(super) struct Bindings<Resource> {
    entries: BTreeMap<u64, Entry<Resource>>,
}

#[derive(Default)]
pub(super) struct MissingBindings {
    pub(super) ready: usize,
    pub(super) pending: usize,
    pub(super) interior: usize,
    pub(super) absent: usize,
}

impl<Resource: Clone> Bindings<Resource> {
    pub(super) fn new() -> Self {
        Self { entries: BTreeMap::new() }
    }

    /// Record that the old contents have been superseded. Any producer
    /// that completes late can only fill this specific generation. The
    /// caller supplies a submission event, not a recording timestamp.
    pub(super) fn reserve(&mut self, guest: u64, extent: Extent) -> Option<Pending<Resource>> {
        let bytes = extent.bytes();
        let end = guest.checked_add(bytes)?;
        if guest == 0 || bytes == 0 || end > 1 << 40 || !guest.is_multiple_of(256) {
            return None;
        }
        self.forget_range(guest, bytes);
        let native = Arc::new(OnceLock::new());
        let pending = Pending(Arc::downgrade(&native));
        let confirmed_bytes = if let Extent::Confirmed(bytes) = extent { Some(bytes) } else { None };
        let copy_bound = if let Extent::CopyBound(bytes) = extent { Some(bytes) } else { None };
        self.entries.insert(guest, Entry { end, confirmed_bytes, copy_bound, native, compact: None });
        Some(pending)
    }

    /// Record an ordered copy of a complete geometry. It shares the
    /// source generation as it was at the copy, even if its GPU work has
    /// yet to finish. An unknown source invalidates the destination.
    pub(super) fn copy(&mut self, destination: u64, source: u64, bytes: u64) -> bool {
        if destination == source {
            return self.entries.contains_key(&source);
        }
        // A whole ordered copy of the established capacity covers the
        // structure and its padding. The original stays provisional until
        // its post-build header is read.
        let known = self.entries.get(&source).filter(|entry| {
            entry.confirmed_bytes == Some(bytes) || entry.copy_bound == Some(bytes)
        })
            .map(|entry| Arc::clone(&entry.native));
        self.forget_range(destination, bytes);
        if let Some(native) = known
            && destination != 0 && destination.is_multiple_of(256)
            && let Some(end) = destination.checked_add(bytes).filter(|&end| end <= 1 << 40)
        {
            self.entries.insert(destination, Entry {
                end, confirmed_bytes: Some(bytes), copy_bound: None, native, compact: None,
            });
            return true;
        }
        false
    }

    /// A typed clone keeps the original size. Compaction preserves geometry
    /// but has its own size, so its destination is provisional until checked.
    /// A pending source is shared as the generation at this submission.
    pub(super) fn copy_structure(&mut self, destination: u64, source: u64, compact: bool, capacity: usize) -> bool {
        let producer = self.entries.get(&source).filter(|entry| entry.available()).map(|entry| {
            (Arc::clone(&entry.native), entry.confirmed_bytes.filter(|_| !compact))
        });
        let bytes = producer.as_ref().and_then(|(_, bytes)| *bytes).unwrap_or(Extent::AddressOnly.bytes());
        let Some(end) = destination.checked_add(bytes).filter(|&end| end <= 1 << 40) else { return false };
        self.forget_range(destination, bytes);
        if self.entries.len() < capacity && let Some((native, confirmed_bytes)) = producer {
            self.entries.insert(destination, Entry { end, confirmed_bytes, copy_bound: None, native, compact: None });
            return true;
        }
        false
    }

    /// The typed compact may use at most the measured source allocation.
    /// Hold that conservative range until the GPU gives the exact size.
    /// If the upper bound overlaps another binding, leave it provisional.
    pub(super) fn prepare_compact_extent(&mut self, destination: u64, source: u64) -> Option<CompactPending> {
        let producer = self.entries.get(&source)?;
        let bound = producer.copy_bound.or(producer.confirmed_bytes)?;
        let end = destination.checked_add(bound).filter(|&end| end <= 1 << 40)?;
        let alias = self.entries.get(&destination)?;
        if alias.confirmed_bytes.is_some() || !Arc::ptr_eq(&producer.native, &alias.native)
            || self.entries.range(..destination).next_back().is_some_and(|(_, before)| before.end > destination)
            || self.entries.range((std::ops::Bound::Excluded(destination), std::ops::Bound::Excluded(end))).next().is_some()
        {
            return None;
        }
        let token = Arc::new(());
        let pending = CompactPending(Arc::downgrade(&token));
        let alias = self.entries.get_mut(&destination)?;
        alias.end = end;
        alias.compact = Some(CompactExtent { token, narrowed: false });
        Some(pending)
    }

    /// Validate the copied size against the untouched range. A proof from
    /// an earlier copy cannot promote a newer reservation at this address.
    pub(super) fn confirm_compact_extent(&mut self, destination: u64, pending: &CompactPending, bytes: u64) -> bool {
        let Some(entry) = self.entries.get_mut(&destination) else { return false };
        let Some(extent) = entry.pending_extent(pending) else { return false };
        if bytes < 128 || !bytes.is_multiple_of(64) || bytes > entry.end - destination {
            if extent.narrowed {
                self.entries.remove(&destination);
            }
            return false;
        }
        entry.end = destination + bytes;
        entry.confirmed_bytes = Some(bytes);
        entry.compact = None;
        true
    }

    pub(super) fn compact_extent_narrowed(&self, destination: u64, pending: &CompactPending) -> bool {
        self.entries.get(&destination).and_then(|entry| entry.pending_extent(pending))
            .is_some_and(|extent| extent.narrowed)
    }

    pub(super) fn forget_range(&mut self, start: u64, bytes: u64) {
        if bytes == 0 {
            return;
        }
        // Allocations are disjoint. At most one of the earlier entries
        // intersects the write, even if the write begins inside it.
        if let Some((&guest, entry)) = self.entries.range_mut(..start).next_back()
            && entry.end > start
        {
            if entry.can_narrow(guest, start) {
                // The write may only overlap our conservative bound.
                // Hide the alias until its own header proves it fits the
                // untouched prefix. A write at the base still removes it.
                entry.end = start;
                entry.compact.as_mut().expect("compact reservation").narrowed = true;
            } else {
                self.entries.remove(&guest);
            }
        }
        let end = start.saturating_add(bytes);
        let overwritten: Vec<_> = self.entries.range(start..end).map(|(&guest, _)| guest).collect();
        for guest in overwritten {
            self.entries.remove(&guest);
        }
    }

    /// Copy references, sorted for the GPU's lookup. The consumer must
    /// hold the returned resources through the last traversal that names
    /// them. A later overwrite of an address does not change this snapshot.
    #[cfg(test)]
    pub(super) fn snapshot(&self) -> Vec<(u64, Resource)> {
        self.entries.iter()
            .filter_map(|(&guest, entry)| Some((guest, entry.native.get()?.clone())))
            .collect()
    }

    pub(super) fn snapshot_with_proof(&self) -> Vec<(u64, Resource, bool)> {
        self.entries.iter()
            .filter(|(_, entry)| entry.available())
            .filter_map(|(&guest, entry)| Some((guest, entry.native.get()?.clone(), entry.confirmed_bytes.is_some())))
            .collect()
    }

    pub(super) fn still_current(&self, snapshot: &[(u64, Resource, bool)]) -> bool
    where
        Resource: PartialEq,
    {
        snapshot.iter().all(|(guest, native, exact)| {
            self.entries.get(guest).is_some_and(|entry| {
                entry.available() && entry.native.get() == Some(native) && (!exact || entry.confirmed_bytes.is_some())
            })
        })
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn contains(&self, address: u64) -> bool {
        self.entries.contains_key(&address)
    }

    pub(super) fn ready(&self, address: u64) -> Option<&Resource> {
        self.entries.get(&address).filter(|entry| entry.available())?.native.get()
    }

    pub(super) fn span(&self, address: u64) -> Option<u64> {
        self.entries.get(&address).map(|entry| entry.end - address)
    }

    pub(super) fn exact_len(&self) -> usize {
        self.entries.values().filter(|entry| entry.confirmed_bytes.is_some() && entry.native.get().is_some()).count()
    }

    /// The lookup snapshot may be older than this table. Classify the
    /// sampled missing addresses once, as they stand at readback.
    pub(super) fn classify_missing(&self, addresses: &[u64]) -> MissingBindings {
        let addresses: BTreeSet<_> = addresses.iter().copied().filter(|&at| at != 0).collect();
        let mut counts = MissingBindings::default();
        for at in addresses {
            if let Some(entry) = self.entries.get(&at) {
                if entry.available() && entry.native.get().is_some() {
                    counts.ready += 1;
                } else {
                    counts.pending += 1;
                }
            } else if self.entries.range(..at).next_back().is_some_and(|(_, entry)| entry.end > at) {
                counts.interior += 1;
            } else {
                counts.absent += 1;
            }
        }
        counts
    }

    /// Promote only the still-current reservation. An overlapping
    /// allocation would make the observed range ambiguous.
    pub(super) fn confirm_extent(&mut self, guest: u64, pending: &Pending<Resource>, bytes: u64) -> bool {
        let Some(end) = guest.checked_add(bytes).filter(|&end| end <= 1 << 40) else { return false };
        if bytes < 128 || self.entries.range((std::ops::Bound::Excluded(guest), std::ops::Bound::Excluded(end))).next().is_some() {
            return false;
        }
        let Some(entry) = self.entries.get_mut(&guest) else { return false };
        if !pending.0.ptr_eq(&Arc::downgrade(&entry.native)) {
            return false;
        }
        if entry.copy_bound.is_some_and(|answer| bytes > answer) {
            entry.copy_bound = None;
        }
        entry.end = entry.copy_bound.map_or(end, |answer| end.max(guest + answer));
        entry.confirmed_bytes = Some(bytes);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn compact_proofs_expire_on_overlap_or_destination_reuse() {
        let source = 0x1_0000_1000;
        let copy = source + 4096;
        let mut table = Bindings::new();
        assert!(table.reserve(source, Extent::Confirmed(1024)).unwrap().publish(1));
        assert!(table.copy_structure(copy, source, true, 8));
        let first = table.prepare_compact_extent(copy, source).unwrap();
        assert!(!table.confirm_compact_extent(copy, &first, 1088));
        table.forget_range(copy + 640, 64);
        assert!(!table.confirm_compact_extent(copy, &first, 704));
        assert!(!table.contains(copy));
        assert!(table.copy_structure(copy, source, true, 8));
        let latest = table.prepare_compact_extent(copy, source).unwrap();
        assert!(!table.confirm_compact_extent(copy, &first, 512));
        assert!(table.confirm_compact_extent(copy, &latest, 512));
        assert_eq!(table.span(copy), Some(512));
        assert_eq!(table.exact_len(), 2);
    }

    #[test]
    fn compact_alias_needs_its_own_proof_after_the_reserved_tail_is_reused() {
        let source = 0x1_0000_1000;
        let copy = source + 4096;
        let mut table = Bindings::new();
        assert!(table.reserve(source, Extent::Confirmed(1024)).unwrap().publish(1));
        assert!(table.copy_structure(copy, source, true, 8));
        let pending = table.prepare_compact_extent(copy, source).unwrap();
        assert!(table.reserve(copy + 768, Extent::Confirmed(256)).unwrap().publish(2));
        table.forget_range(copy + 640, 64);

        assert!(table.ready(copy).is_none());
        assert!(!table.snapshot_with_proof().iter().any(|entry| entry.0 == copy));
        assert!(!table.copy_structure(copy + 2048, copy, false, 8));
        assert!(table.confirm_compact_extent(copy, &pending, 512));
        assert_eq!(table.ready(copy), Some(&1));
        assert_eq!(table.ready(copy + 768), Some(&2));
        assert_eq!(table.span(copy), Some(512));
    }

    #[test]
    fn retirement_rejects_old_recordings_only_for_affected_ranges() {
        let mut epochs = AllocationEpochs::default();
        let old = epochs.capture();
        epochs.changed(0x1000..0x2000);
        assert!(!epochs.still_owned(old, 0x0f00, 0x200));
        assert!(!epochs.still_owned(old, 0x1f00, 0x200));
        assert!(epochs.still_owned(old, 0x2000, 0x100));
        assert!(epochs.still_owned(epochs.capture(), 0x1800, 0x100));
    }

    #[test]
    fn overwritten_retirement_history_refuses_an_unprovable_generation() {
        let mut epochs = AllocationEpochs::default();
        let old = epochs.capture();
        epochs.changed(10..20);
        let newer = epochs.capture();
        for _ in 0..AllocationEpochs::CAPACITY {
            epochs.changed(30..40);
        }
        assert!(!epochs.still_owned(old, 10, 1));
        assert!(epochs.still_owned(newer, 10, 1));
        assert!(!epochs.still_owned(newer, 30, 1));
    }

    #[test]
    fn late_results_cannot_resurrect_a_superseded_destination() {
        let mut table = Bindings::new();
        let guest = 0x1_0000_0100;
        let earlier = table.reserve(guest, Extent::Confirmed(128)).unwrap();
        let current = table.reserve(guest, Extent::Confirmed(128)).unwrap();
        assert!(!earlier.publish(10));
        assert!(current.publish(11));
        assert!(!current.publish(12));
        table.forget_range(guest + 64, 4);
        let next = table.reserve(guest, Extent::Confirmed(128)).unwrap();
        assert!(!current.publish(13));
        assert!(next.publish(14));
        assert_eq!(table.snapshot(), vec![(guest, 14)]);
    }

    #[test]
    fn snapshots_pin_the_original_geometry_and_copy_checks_the_source() {
        let source = 0x1_0000_0200;
        let alias = 0x1_0000_0100;
        let mut table = Bindings::new();
        let ready = table.reserve(source, Extent::Confirmed(128)).unwrap();
        assert!(ready.publish(Arc::new(4)));
        assert!(table.copy(alias, source, 128));
        let original = table.snapshot();
        assert!(!table.copy(alias, source, 127));
        let changing = table.reserve(source, Extent::Confirmed(128)).unwrap();
        assert!(table.copy(alias, source, 128));
        assert!(table.snapshot().is_empty());
        let newer = table.reserve(source, Extent::Confirmed(128)).unwrap();
        assert!(changing.publish(Arc::new(9)));
        assert!(newer.publish(Arc::new(12)));
        assert_eq!(original, vec![(alias, Arc::new(4)), (source, Arc::new(4))]);
        assert_eq!(table.snapshot(), vec![(alias, Arc::new(9)), (source, Arc::new(12))]);
    }

    #[test]
    fn an_unknown_extent_can_match_its_address_but_cannot_be_copied() {
        let mut table = Bindings::new();
        let address = 0x1_0000_0100;
        let pending = table.reserve(address, Extent::AddressOnly).unwrap();
        assert!(pending.publish(7));
        assert!(!table.copy(address + 256, address, 256));
        assert_eq!(table.exact_len(), 0);
        assert_eq!(table.snapshot(), vec![(address, 7)]);
        assert!(table.confirm_extent(address, &pending, 512));
        assert!(!table.copy(address + 0x1000, address, 256));
        assert!(table.copy(address + 0x1000, address, 512));
    }

    #[test]
    fn typed_compaction_pins_the_source_generation_without_proving_the_extent() {
        let source = 0x1_0000_1000;
        let copy = 0x1_0000_2000;
        let mut table = Bindings::new();
        let pending = table.reserve(source, Extent::Confirmed(512)).unwrap();
        assert!(table.copy_structure(copy, source, true, 4));
        let newer = table.reserve(source, Extent::Confirmed(512)).unwrap();
        assert!(pending.publish(10));
        assert!(newer.publish(20));
        assert_eq!(table.snapshot_with_proof(), [(source, 20, true), (copy, 10, false)]);
        assert!(!table.copy_structure(copy, source + 4096 * 7, true, 4));
        assert_eq!(table.snapshot_with_proof(), [(source, 20, true)]);
    }

    #[test]
    fn a_typed_clone_keeps_the_confirmed_extent_and_invalidates_overlaps() {
        let source = 0x1_0000_1000;
        let copy = 0x1_0000_2000;
        let mut table = Bindings::new();
        assert!(table.reserve(source, Extent::Confirmed(512)).unwrap().publish(10));
        assert!(table.reserve(copy + 256, Extent::Confirmed(256)).unwrap().publish(11));
        assert!(table.copy_structure(copy, source, false, 2));
        assert_eq!(table.snapshot_with_proof(), [(source, 10, true), (copy, 10, true)]);
        table.forget_range(copy + 511, 1);
        assert_eq!(table.snapshot_with_proof(), [(source, 10, true)]);
    }

    #[test]
    fn a_whole_answered_copy_waits_for_the_original_submission() {
        let mut table = Bindings::new();
        let source = 0x1_0000_0100;
        let first = source + 0x1000;
        let second = first + 0x1000;
        let pending = table.reserve(source, Extent::CopyBound(512)).unwrap();
        assert!(!table.copy(first, source, 256));
        assert!(table.copy(first, source, 512));
        assert!(table.copy(second, first, 512));
        assert!(table.snapshot_with_proof().is_empty());
        table.forget_range(source + 400, 4);
        assert!(pending.publish(7));
        assert_eq!(table.snapshot_with_proof(), [(first, 7, true), (second, 7, true)]);
        table.forget_range(first + 400, 4);
        assert_eq!(table.snapshot_with_proof(), [(second, 7, true)]);
    }

    #[test]
    fn a_smaller_header_keeps_the_whole_answered_capacity_copyable() {
        let mut table = Bindings::new();
        let source = 0x1_0000_0100;
        let destination = source + 0x1000;
        let pending = table.reserve(source, Extent::CopyBound(512)).unwrap();
        assert!(pending.publish(7));
        assert_eq!(table.snapshot_with_proof(), [(source, 7, false)]);
        assert!(table.confirm_extent(source, &pending, 256));
        assert!(table.copy(destination, source, 512));
        assert_eq!(table.snapshot_with_proof(), [(source, 7, true), (destination, 7, true)]);
    }

    #[test]
    fn missing_samples_distinguish_inside_pending_and_absent_addresses() {
        let mut table = Bindings::new();
        let ready = 0x1_0000_0100;
        let pending = ready + 1024;
        assert!(table.reserve(ready, Extent::Confirmed(512)).unwrap().publish(3));
        assert!(table.reserve(pending, Extent::AddressOnly).is_some());
        let counts = table.classify_missing(&[0, ready, ready + 256, ready + 256, pending, pending + 256]);
        assert_eq!((counts.ready, counts.pending, counts.interior, counts.absent), (1, 1, 1, 1));
    }

    #[test]
    fn unrelated_publication_does_not_age_a_snapshot() {
        let mut table = Bindings::new();
        let guest = 0x1_0000_0100;
        assert!(table.reserve(guest, Extent::Confirmed(128)).unwrap().publish(2));
        let snapshot = table.snapshot_with_proof();
        assert!(table.reserve(guest + 256, Extent::Confirmed(128)).unwrap().publish(5));
        assert!(table.still_current(&snapshot));
        assert!(table.reserve(guest, Extent::Confirmed(128)).unwrap().publish(3));
        assert!(!table.still_current(&snapshot));
    }
}
