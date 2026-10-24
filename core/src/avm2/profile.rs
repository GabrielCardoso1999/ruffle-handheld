//! Optional, bounded method timing. This keeps no GC objects or ABC files alive.
use super::function::display_function;
use super::method::Method;
use crate::string::WString;
use fnv::FnvHashMap;
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;
use swf::avm2::types::AbcFile;
use web_time::Instant;

const MAX_METHODS: usize = 16384;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Kind {
    Overflow,
    Bytecode,
    Native,
    FastNative,
    Prepare,
    Verify,
    TimelineConstruct,
    TimelineScripts,
    TimelineBroadcast,
    TimelineCleanup,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Key {
    Method(Kind, usize, u32),
    FastNative(usize),
    Phase(Kind),
}

#[derive(Default)]
struct Timings {
    calls: u64,
    inclusive: Duration,
    exclusive: Duration,
    max: Duration,
}

struct Entry {
    kind: Kind,
    name: String,
    // A weak control block prevents the ABC address being reused as a new key.
    _abc: Option<Weak<AbcFile>>,
    timing: Timings,
}

struct Frame {
    entry: usize,
    started: Instant,
    children: Duration,
}

pub(crate) struct Profiler {
    entries: Vec<Entry>,
    keys: FnvHashMap<Key, usize>,
    stack: Vec<Frame>,
    last_report: Instant,
    bound_objects: usize,
    bound_slots: usize,
    bound_entries: usize,
    bound_bytes: i64,
    native_inline_calls: usize,
    native_heap_calls: usize,
    vtables: usize,
    inherited_trait_maps: usize,
    inherited_trait_entries: usize,
    verified_methods: usize,
    verified_bytes: usize,
    verified_capacity_bytes: usize,
    property_hits: [u64; 3],
    property_misses: [u64; 3],
    property_disabled: [u64; 3],
    property_evictions: u64,
    property_cache_bytes: usize,
    construct_visits: u64,
    construct_leaf_skips: u64,
    construct_unallocated: u64,
    construct_tree_skips: u64,
    script_visits: u64,
    script_pending: u64,
    script_gotos: u64,
    scripts_executed: u64,
    script_tree_visits: u64,
    script_tree_skips: u64,
    stale_script_skips: u64,
    orphan_scans: u64,
    orphan_entries: u64,
    orphan_peak: usize,
    orphan_cleanup_calls: u64,
    orphan_cleanup_skips: u64,
    orphan_cleanup_entries: u64,
    orphan_work_hits: u64,
    orphan_work_rebuilds: u64,
    orphan_work_tests: u64,
    orphan_work_fallbacks: u64,
    gc_updates: u64,
    gc_elapsed: Duration,
    gc_max: Duration,
    orphan_gc_credit: usize,
}

pub(crate) struct Span(Rc<RefCell<Profiler>>);

impl Profiler {
    pub(super) fn from_env() -> Option<Rc<RefCell<Self>>> {
        std::env::var_os("TRIMUI_PROFILE_AVM2").map(|_| Rc::new(RefCell::new(Self::new())))
    }

    fn new() -> Self {
        Self {
            entries: vec![Entry {
                kind: Kind::Overflow,
                name: "<profile overflow>".into(),
                _abc: None,
                timing: Timings::default(),
            }],
            keys: Default::default(),
            stack: Vec::new(),
            last_report: Instant::now(),
            bound_objects: 0,
            bound_slots: 0,
            bound_entries: 0,
            bound_bytes: 0,
            native_inline_calls: 0,
            native_heap_calls: 0,
            vtables: 0,
            inherited_trait_maps: 0,
            inherited_trait_entries: 0,
            verified_methods: 0,
            verified_bytes: 0,
            verified_capacity_bytes: 0,
            property_hits: [0; 3],
            property_misses: [0; 3],
            property_disabled: [0; 3],
            property_evictions: 0,
            property_cache_bytes: 0,
            construct_visits: 0,
            construct_leaf_skips: 0,
            construct_unallocated: 0,
            construct_tree_skips: 0,
            script_visits: 0,
            script_pending: 0,
            script_gotos: 0,
            scripts_executed: 0,
            script_tree_visits: 0,
            script_tree_skips: 0,
            stale_script_skips: 0,
            orphan_scans: 0,
            orphan_entries: 0,
            orphan_peak: 0,
            orphan_cleanup_calls: 0,
            orphan_cleanup_skips: 0,
            orphan_cleanup_entries: 0,
            orphan_work_hits: 0,
            orphan_work_rebuilds: 0,
            orphan_work_tests: 0,
            orphan_work_fallbacks: 0,
            gc_updates: 0,
            gc_elapsed: Duration::ZERO,
            gc_max: Duration::ZERO,
            orphan_gc_credit: 0,
        }
    }

    fn entry(
        &mut self,
        key: Key,
        kind: Kind,
        label: impl FnOnce() -> (String, Option<Weak<AbcFile>>),
    ) -> usize {
        if let Some(index) = self.keys.get(&key) {
            return *index;
        }
        if self.entries.len() >= MAX_METHODS {
            return 0;
        }
        let (name, abc) = label();
        let index = self.entries.len();
        self.entries.push(Entry {
            kind,
            name: name.chars().take(256).collect(),
            _abc: abc,
            timing: Timings::default(),
        });
        self.keys.insert(key, index);
        index
    }

    #[inline]
    pub(super) fn method(
        profile: &Option<Rc<RefCell<Self>>>,
        method: Method<'_>,
        kind: Kind,
    ) -> Option<Span> {
        let profile = profile.as_ref()?;
        let mut state = profile.borrow_mut();
        let (abc, index) = method.profile_key();
        let key = if matches!(kind, Kind::Prepare | Kind::Verify) {
            Key::Phase(kind)
        } else {
            Key::Method(kind, abc, index)
        };
        let entry = state.entry(key, kind, || {
            if matches!(kind, Kind::Prepare | Kind::Verify) {
                return (format!("{kind:?} (all methods)"), None);
            }
            let mut name = WString::new();
            display_function(&mut name, method);
            (
                name.to_utf8_lossy().into_owned(),
                Some(method.profile_abc()),
            )
        });
        state.stack.push(Frame {
            entry,
            started: Instant::now(),
            children: Duration::ZERO,
        });
        drop(state);
        Some(Span(profile.clone()))
    }

    #[inline]
    pub(super) fn fast_native(profile: &Option<Rc<RefCell<Self>>>, pointer: usize) -> Option<Span> {
        let profile = profile.as_ref()?;
        let mut state = profile.borrow_mut();
        let entry = state.entry(Key::FastNative(pointer), Kind::FastNative, || {
            (format!("fastcall@{pointer:#x}"), None)
        });
        state.stack.push(Frame {
            entry,
            started: Instant::now(),
            children: Duration::ZERO,
        });
        drop(state);
        Some(Span(profile.clone()))
    }

    #[inline]
    pub(super) fn phase(profile: &Option<Rc<RefCell<Self>>>, kind: Kind) -> Option<Span> {
        let profile = profile.as_ref()?;
        let mut state = profile.borrow_mut();
        let entry = state.entry(Key::Phase(kind), kind, || (format!("{kind:?}"), None));
        state.stack.push(Frame {
            entry,
            started: Instant::now(),
            children: Duration::ZERO,
        });
        drop(state);
        Some(Span(profile.clone()))
    }

    fn finish(&mut self, finished: Instant) {
        let frame = self.stack.pop().expect("balanced AVM2 profiler spans");
        let elapsed = finished.duration_since(frame.started);
        let timing = &mut self.entries[frame.entry].timing;
        timing.calls += 1;
        timing.inclusive += elapsed;
        timing.exclusive += elapsed.saturating_sub(frame.children);
        timing.max = timing.max.max(elapsed);
        if let Some(parent) = self.stack.last_mut() {
            parent.children += elapsed;
        }
    }

    pub(super) fn report(&mut self) -> bool {
        if !self.stack.is_empty() {
            return false;
        }
        let elapsed = self.last_report.elapsed();
        if elapsed < Duration::from_secs(10) {
            return false;
        }
        let mut active: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| entry.timing.calls > 0)
            .collect();
        active.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.timing.exclusive));
        eprintln!(
            "AVM2PROFILE period_ms={:.3} methods={} self_ms={:.3}",
            elapsed.as_secs_f64() * 1000.0,
            active.len(),
            active
                .iter()
                .map(|entry| entry.timing.exclusive.as_secs_f64() * 1000.0)
                .sum::<f64>()
        );
        for kind in [
            Kind::Bytecode,
            Kind::Native,
            Kind::FastNative,
            Kind::Prepare,
            Kind::Verify,
            Kind::Overflow,
            Kind::TimelineConstruct,
            Kind::TimelineScripts,
            Kind::TimelineBroadcast,
            Kind::TimelineCleanup,
        ] {
            let self_ms: f64 = active
                .iter()
                .filter(|entry| entry.kind == kind)
                .map(|entry| entry.timing.exclusive.as_secs_f64() * 1000.0)
                .sum();
            eprintln!("AVM2KIND kind={kind:?} self_ms={self_ms:.3}");
        }
        eprintln!(
            "AVM2VERIFY methods_total={} code_len_MiB={:.3} code_cap_MiB={:.3}",
            self.verified_methods,
            self.verified_bytes as f64 / 1048576.0,
            self.verified_capacity_bytes as f64 / 1048576.0
        );
        eprintln!(
            "AVM2TRAITS vtables_total={} inherited_maps={} inherited_entries={}",
            self.vtables, self.inherited_trait_maps, self.inherited_trait_entries,
        );
        eprintln!(
            "AVM2ARGS nonempty_inline_calls={} heap_calls={}",
            self.native_inline_calls, self.native_heap_calls,
        );
        eprintln!(
            "AVM2TREE construct_visits={} constructed_leaf_skips={} unallocated_visits={} script_visits={} pending_script_visits={} queued_goto_visits={} scripts_executed={} script_tree_visits={} script_tree_skips={} stale_script_skips={} construct_tree_skips={}",
            self.construct_visits,
            self.construct_leaf_skips,
            self.construct_unallocated,
            self.script_visits,
            self.script_pending,
            self.script_gotos,
            self.scripts_executed,
            self.script_tree_visits,
            self.script_tree_skips,
            self.stale_script_skips,
            self.construct_tree_skips
        );
        self.construct_visits = 0;
        self.construct_leaf_skips = 0;
        self.construct_unallocated = 0;
        self.construct_tree_skips = 0;
        self.script_visits = 0;
        self.script_pending = 0;
        self.script_gotos = 0;
        self.scripts_executed = 0;
        self.script_tree_visits = 0;
        self.script_tree_skips = 0;
        self.stale_script_skips = 0;
        eprintln!(
            "AVM2ORPHANS scans={} entries_visited={} peak_entries={}",
            self.orphan_scans, self.orphan_entries, self.orphan_peak
        );
        self.orphan_scans = 0;
        self.orphan_entries = 0;
        self.orphan_peak = 0;
        eprintln!(
            "AVM2ORPHANWORK cache_hits={} rebuilds={} fused_rebuild_entries={} fallback_entries={}",
            self.orphan_work_hits, self.orphan_work_rebuilds,
            self.orphan_work_tests, self.orphan_work_fallbacks,
        );
        eprintln!(
            "AVM2ORPHANCLEANUP calls={} skips={} entries_visited={}",
            self.orphan_cleanup_calls, self.orphan_cleanup_skips, self.orphan_cleanup_entries,
        );
        self.orphan_cleanup_calls = 0;
        self.orphan_cleanup_skips = 0;
        self.orphan_cleanup_entries = 0;
        self.orphan_work_hits = 0;
        self.orphan_work_rebuilds = 0;
        self.orphan_work_tests = 0;
        self.orphan_work_fallbacks = 0;
        eprintln!(
            "AVM2GC timed_updates={} total_ms={:.3} max_ms={:.3} orphan_credit_KiB={:.3}",
            self.gc_updates,
            self.gc_elapsed.as_secs_f64() * 1000.0,
            self.gc_max.as_secs_f64() * 1000.0,
            self.orphan_gc_credit as f64 / 1024.0,
        );
        self.gc_updates = 0;
        self.gc_elapsed = Duration::ZERO;
        self.gc_max = Duration::ZERO;
        self.orphan_gc_credit = 0;
        eprintln!(
            "AVM2BOUND objects_total={} dense_min_slots={} entries_total={} allocated_MiB={:.3} dense_min_MiB={:.3}",
            self.bound_objects,
            self.bound_slots,
            self.bound_entries,
            self.bound_bytes as f64 / 1048576.0,
            self.bound_slots as f64
                * std::mem::size_of::<Option<super::FunctionObject<'_>>>() as f64
                / 1048576.0,
        );
        for (index, access) in ["get", "set", "call"].into_iter().enumerate() {
            eprintln!(
                "AVM2PROPERTY access={} hits={} misses={} disabled={} evictions={} cache_KiB={:.3}",
                access,
                self.property_hits[index],
                self.property_misses[index],
                self.property_disabled[index],
                self.property_evictions,
                self.property_cache_bytes as f64 / 1024.0,
            );
        }
        self.property_hits = [0; 3];
        self.property_misses = [0; 3];
        self.property_disabled = [0; 3];
        self.property_evictions = 0;
        for entry in active.iter().take(20) {
            let timing = &entry.timing;
            eprintln!(
                "AVM2METHOD kind={:?} calls={} self_ms={:.3} total_ms={:.3} max_ms={:.3} name={:?}",
                entry.kind,
                timing.calls,
                timing.exclusive.as_secs_f64() * 1000.0,
                timing.inclusive.as_secs_f64() * 1000.0,
                timing.max.as_secs_f64() * 1000.0,
                entry.name
            );
        }
        for entry in &mut self.entries {
            entry.timing = Timings::default();
        }
        self.last_report = Instant::now();
        true
    }

    pub(crate) fn record_construct_visit(&mut self, skipped: bool, unallocated: bool) {
        self.construct_visits += 1;
        self.construct_leaf_skips += u64::from(skipped);
        self.construct_unallocated += u64::from(unallocated);
    }

    pub(crate) fn record_construct_tree_skip(&mut self) {
        self.construct_tree_skips += 1;
    }

    pub(crate) fn record_script_tree_visit(&mut self, skipped: bool) {
        self.script_tree_visits += 1;
        self.script_tree_skips += u64::from(skipped);
    }

    pub(crate) fn record_stale_script_skip(&mut self) {
        self.stale_script_skips += 1;
    }

    pub(crate) fn record_orphan_cleanup(&mut self, skipped: bool, entries: usize) {
        self.orphan_cleanup_calls += 1;
        self.orphan_cleanup_skips += u64::from(skipped);
        self.orphan_cleanup_entries += entries as u64;
    }

    pub(crate) fn record_orphan_scan(&mut self, pool_size: usize, entries: usize) {
        self.orphan_scans += 1;
        self.orphan_entries += entries as u64;
        self.orphan_peak = self.orphan_peak.max(pool_size);
    }

    pub(crate) fn record_orphan_work_cache(&mut self, hit: bool, tested: usize) {
        self.orphan_work_hits += u64::from(hit);
        self.orphan_work_rebuilds += u64::from(!hit);
        self.orphan_work_tests += tested as u64;
    }

    pub(crate) fn record_orphan_work_fallback(&mut self, entries: usize) {
        self.orphan_work_fallbacks += entries as u64;
    }

    pub(crate) fn record_gc_update(&mut self, elapsed: Duration) {
        self.gc_updates += 1;
        self.gc_elapsed += elapsed;
        self.gc_max = self.gc_max.max(elapsed);
    }

    pub(crate) fn record_orphan_gc_credit(&mut self, bytes: usize) {
        self.orphan_gc_credit = self.orphan_gc_credit.saturating_add(bytes);
    }

    pub(crate) fn record_script_visit(&mut self, pending: bool, goto: bool) {
        self.script_visits += 1;
        self.script_pending += u64::from(pending);
        self.script_gotos += u64::from(goto);
    }

    pub(crate) fn record_script_execution(&mut self) {
        self.scripts_executed += 1;
    }

    pub(super) fn record_bound_cache_growth(
        &mut self,
        before: (usize, usize, usize),
        after: (usize, usize, usize),
    ) {
        if before.0 == 0 && after.0 != 0 {
            self.bound_objects += 1;
        }
        self.bound_slots = self.bound_slots.saturating_add(after.0 - before.0);
        self.bound_entries += after.1 - before.1;
        self.bound_bytes += after.2 as i64 - before.2 as i64;
    }

    pub(super) fn record_property_cache(
        &mut self,
        access: super::property_cache::Access,
        outcome: super::property_cache::Outcome,
        bytes: usize,
    ) {
        use super::property_cache::Outcome;
        let index = access as usize;
        match outcome {
            Outcome::Hit => self.property_hits[index] += 1,
            Outcome::Miss { evicted } => {
                self.property_misses[index] += 1;
                self.property_evictions += u64::from(evicted);
            }
            Outcome::Disabled => self.property_disabled[index] += 1,
        }
        self.property_cache_bytes = bytes;
    }

    pub(super) fn record_native_arguments(&mut self, count: usize, heap: bool) {
        if heap {
            self.native_heap_calls += 1;
        } else if count > 0 {
            self.native_inline_calls += 1;
        }
    }

    pub(super) fn record_vtable(&mut self, inherited: bool, entries: usize) {
        self.vtables += 1;
        if inherited {
            self.inherited_trait_maps += 1;
            self.inherited_trait_entries += entries;
        }
    }

    pub(super) fn record_verified(&mut self, length_bytes: usize, capacity_bytes: usize) {
        self.verified_methods += 1;
        self.verified_bytes += length_bytes;
        self.verified_capacity_bytes += capacity_bytes;
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        self.0.borrow_mut().finish(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_calls_and_recursion_do_not_double_count_exclusive_time() {
        let mut profile = Profiler::new();
        let start = Instant::now();
        profile.stack.push(Frame {
            entry: 0,
            started: start,
            children: Duration::ZERO,
        });
        profile.stack.push(Frame {
            entry: 0,
            started: start + Duration::from_millis(2),
            children: Duration::ZERO,
        });
        profile.finish(start + Duration::from_millis(5));
        profile.finish(start + Duration::from_millis(10));
        assert_eq!(profile.entries[0].timing.calls, 2);
        assert_eq!(
            profile.entries[0].timing.inclusive,
            Duration::from_millis(13)
        );
        assert_eq!(
            profile.entries[0].timing.exclusive,
            Duration::from_millis(10)
        );
        assert!(profile.stack.is_empty());
    }
    #[test]
    fn metadata_is_bounded_and_overflow_is_counted() {
        let mut profile = Profiler::new();
        for index in 0..MAX_METHODS + 10 {
            profile.entry(Key::FastNative(index), Kind::FastNative, || {
                ("native".into(), None)
            });
        }
        assert_eq!(profile.entries.len(), MAX_METHODS);
        assert_eq!(
            profile.entry(Key::FastNative(usize::MAX), Kind::FastNative, || panic!(
                "overflow must not allocate a name"
            )),
            0
        );
    }
}
