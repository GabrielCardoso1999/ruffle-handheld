//! Optional live census of constructor/display-created AVM2 receivers. Native
//! factories that bypass construction are not covered; this is not a heap dump.
use super::object::{Object, ScriptObjectData, TObject};
use super::vtable::{VTable, WeakVTable};
use fnv::{FnvHashMap, FnvHashSet};
use gc_arena::{Collect, Gc, GcWeak, Mutation};

const MAX_OBJECTS: usize = 32768;

#[derive(Default)]
pub(crate) struct StorageStats {
    pub objects: usize,
    pub base_bytes: usize,
    pub slots: usize,
    pub slot_bytes: usize,
    pub slot_baseline_bytes: usize,
    pub slot_gc_scan_entries: usize,
    pub packed_slot_objects: usize,
    pub slot_metadata_bytes: usize,
    // Declared storage: 32-bit primitive, Number, reference, Any, unresolved.
    pub slot_types: [usize; 5],
    pub dynamic_entries: usize,
    pub empty_dynamic_objects: usize,
    pub dynamic_header_bytes: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use gc_arena::{Arena, Rootable, lock::RefLock};

    #[test]
    fn published_layout_census_is_weak_and_prunes_dead_tables() {
        let mut arena = Arena::<Rootable![Gc<'_, RefLock<ObjectCensus<'_>>>]>::new(|mc| {
            Gc::new(mc, RefLock::new(ObjectCensus::default()))
        });
        arena.mutate(|mc, root| {
            let table = VTable::empty(mc);
            let mut census = root.borrow_mut(mc);
            census.register_vtable(table);
            census.register_vtable(table);
            assert_eq!(
                census.layout_snapshot(mc),
                (1, std::mem::size_of::<usize>())
            );
        });
        arena.finish_cycle();
        arena.mutate(|mc, root| {
            assert_eq!(root.borrow_mut(mc).layout_snapshot(mc), (0, 0));
        });
    }
}

impl StorageStats {
    fn add(&mut self, rhs: Self) {
        self.objects += rhs.objects;
        self.base_bytes += rhs.base_bytes;
        self.slots += rhs.slots;
        self.slot_bytes += rhs.slot_bytes;
        self.slot_baseline_bytes += rhs.slot_baseline_bytes;
        self.slot_gc_scan_entries += rhs.slot_gc_scan_entries;
        self.packed_slot_objects += rhs.packed_slot_objects;
        for (value, other) in self.slot_types.iter_mut().zip(rhs.slot_types) {
            *value += other;
        }
        self.dynamic_entries += rhs.dynamic_entries;
        self.empty_dynamic_objects += rhs.empty_dynamic_objects;
        self.dynamic_header_bytes += rhs.dynamic_header_bytes;
    }
}

#[derive(Default, Collect)]
#[collect(no_drop)]
pub(crate) struct ObjectCensus<'gc> {
    objects: FnvHashMap<usize, GcWeak<'gc, ScriptObjectData<'gc>>>,
    dropped_registrations: usize,
    vtables: FnvHashMap<usize, WeakVTable<'gc>>,
    dropped_vtables: usize,
}

impl<'gc> ObjectCensus<'gc> {
    pub(crate) fn register_vtable(&mut self, table: VTable<'gc>) {
        if self.vtables.contains_key(&table.cache_key()) {
            return;
        }
        if self.vtables.len() == MAX_OBJECTS {
            self.dropped_vtables += 1;
            return;
        }
        self.vtables.insert(table.cache_key(), table.downgrade());
    }

    fn layout_snapshot(&mut self, mc: &Mutation<'gc>) -> (usize, usize) {
        let mut layouts = FnvHashSet::default();
        let mut tables = 0;
        let mut bytes = 0;
        self.vtables.retain(|_, weak| {
            if let Some(table) = weak.upgrade(mc) {
                tables += 1;
                let (header, layout) = table.slot_layout_metadata();
                bytes += header;
                if let Some((key, heap)) = layout {
                    if layouts.insert(key) {
                        bytes += heap;
                    }
                }
                true
            } else {
                false
            }
        });
        (tables, bytes)
    }
    pub(crate) fn from_env() -> Option<Box<Self>> {
        std::env::var_os("TRIMUI_PROFILE_AVM2").map(|_| Box::new(Self::default()))
    }

    pub(crate) fn register(&mut self, object: Object<'gc>) {
        let base = object.gc_base();
        let key = Gc::as_ptr(base) as usize;
        if self.objects.contains_key(&key) {
            return;
        }
        if self.objects.len() == MAX_OBJECTS {
            self.dropped_registrations += 1;
            return;
        }
        self.objects.insert(key, Gc::downgrade(base));
    }

    pub(crate) fn snapshot(&mut self, mc: &Mutation<'gc>) -> StorageStats {
        let mut stats = StorageStats::default();
        let mut tables = FnvHashSet::default();
        let mut layouts = FnvHashSet::default();
        self.objects.retain(|_, weak| {
            if let Some(base) = weak.upgrade(mc) {
                stats.add(base.storage_stats());
                let table = super::object::ScriptObjectWrapper(base).vtable();
                if tables.insert(table.cache_key()) {
                    let (header, layout) = table.slot_layout_metadata();
                    stats.slot_metadata_bytes += header;
                    if let Some((key, heap)) = layout {
                        if layouts.insert(key) {
                            stats.slot_metadata_bytes += heap;
                        }
                    }
                }
                true
            } else {
                false
            }
        });
        stats
    }

    pub(crate) fn report(&mut self, mc: &Mutation<'gc>) {
        let stats = self.snapshot(mc);
        let (tables, metadata) = self.layout_snapshot(mc);
        eprintln!(
            "AVM2SLOTLAYOUT coverage=published_vtables live={} metadata_KiB={:.3} dropped_registrations={}",
            tables,
            metadata as f64 / 1024.0,
            self.dropped_vtables
        );
        eprintln!(
            "AVM2OBJECTS coverage=constructed_receivers live={} base_MiB={:.3} slots={} slot_MiB={:.3} declared_32bit={} declared_number={} declared_reference={} declared_any={} unresolved={} dynamic_entries={} empty_dynamic={} dynamic_headers_KiB={:.3} dropped_registrations={} packed_slot_objects={} slot_baseline_MiB={:.3} slot_saved_MiB={:.3} slot_gc_scan_entries={} slot_metadata_scoped_KiB={:.3}",
            stats.objects,
            stats.base_bytes as f64 / 1048576.0,
            stats.slots,
            stats.slot_bytes as f64 / 1048576.0,
            stats.slot_types[0],
            stats.slot_types[1],
            stats.slot_types[2],
            stats.slot_types[3],
            stats.slot_types[4],
            stats.dynamic_entries,
            stats.empty_dynamic_objects,
            stats.dynamic_header_bytes as f64 / 1024.0,
            self.dropped_registrations,
            stats.packed_slot_objects,
            stats.slot_baseline_bytes as f64 / 1048576.0,
            stats.slot_baseline_bytes.saturating_sub(stats.slot_bytes) as f64 / 1048576.0,
            stats.slot_gc_scan_entries,
            stats.slot_metadata_bytes as f64 / 1024.0,
        );
    }
}
