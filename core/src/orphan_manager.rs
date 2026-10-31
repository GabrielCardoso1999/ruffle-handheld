//! Special handling for AVM2 orphan objects

use crate::context::UpdateContext;
use crate::display_object::{DisplayObject, DisplayObjectWeak, TDisplayObject};
use gc_arena::{Collect, Mutation};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

// Below this size, scanning is cheap enough to use ordinary allocation pacing.
const ORPHAN_GC_PACING_THRESHOLD: usize = 256;
const MAX_SCAN_GC_DEBT: usize = 256 * 1024;

// Shared across players: unrelated invalidations only cause conservative cache
// misses. This avoids a per-display-object pointer or allocation and also stays
// valid if a host moves a player between threads.
static ORPHAN_CONSTRUCT_REVISION: AtomicU64 = AtomicU64::new(1);
static ORPHAN_SCRIPT_REVISION: AtomicU64 = AtomicU64::new(1);
static ORPHAN_CLEANUP_REVISION: AtomicU64 = AtomicU64::new(1);

pub(crate) fn invalidate_orphan_cleanup() {
    ORPHAN_CLEANUP_REVISION.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn invalidate_orphan_work(construct: bool, scripts: bool) {
    if construct {
        ORPHAN_CONSTRUCT_REVISION.fetch_add(1, Ordering::Relaxed);
    }
    if scripts {
        ORPHAN_SCRIPT_REVISION.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
enum WorkKind {
    Construct,
    Scripts,
}

impl WorkKind {
    fn revision(self) -> u64 {
        match self {
            Self::Construct => &ORPHAN_CONSTRUCT_REVISION,
            Self::Scripts => &ORPHAN_SCRIPT_REVISION,
        }
        .load(Ordering::Relaxed)
    }
}

#[derive(Collect)]
#[collect(no_drop)]
struct WorkCache<'gc> {
    // None retains a reusable buffer when callbacks invalidated a rebuild.
    revision: Option<u64>,
    candidates: Rc<Vec<(usize, DisplayObjectWeak<'gc>)>>,
}

trait OrphanPhase<'gc> {
    fn work_kind() -> Option<WorkKind> {
        None
    }
    fn run<T: TDisplayObject<'gc>>(&mut self, object: T, context: &mut UpdateContext<'gc>);
}

struct Enter;
struct Construct;
struct Scripts;

impl<'gc> OrphanPhase<'gc> for Enter {
    #[inline]
    fn run<T: TDisplayObject<'gc>>(&mut self, object: T, context: &mut UpdateContext<'gc>) {
        object.enter_frame(context);
    }
}

impl<'gc> OrphanPhase<'gc> for Construct {
    fn work_kind() -> Option<WorkKind> {
        Some(WorkKind::Construct)
    }
    #[inline]
    fn run<T: TDisplayObject<'gc>>(&mut self, object: T, context: &mut UpdateContext<'gc>) {
        object.construct_frame_if_needed(context);
    }
}

impl<'gc> OrphanPhase<'gc> for Scripts {
    fn work_kind() -> Option<WorkKind> {
        Some(WorkKind::Scripts)
    }
    #[inline]
    fn run<T: TDisplayObject<'gc>>(&mut self, object: T, context: &mut UpdateContext<'gc>) {
        object.run_frame_scripts_if_needed(context);
    }
}

/// The list of 'orphan' objects - these objects have no parent,
/// so we need to manually run their frames in `run_all_phases_avm2` to match
/// Flash's behavior. Clips are added to this list with `add_orphan_movie`.
/// and are removed automatically by `cleanup_dead_orphans`.
///
/// We store `DisplayObjectWeak`, since we don't want to keep these objects
/// alive if they would otherwise be garbage-collected. The movie will
/// stop ticking whenever garbage collection runs if there are no more
/// strong references around (this matches Flash's behavior).
#[derive(Collect)]
#[collect(no_drop)]
pub struct OrphanManager<'gc> {
    orphans: Rc<Vec<DisplayObjectWeak<'gc>>>,
    /// Diagnostic experiment: charge incremental GC for repeated orphan scans.
    scan_gc_debt_enabled: bool,
    adaptive_gc_pacing: bool,
    added_since_update: bool,
    scan_gc_debt: usize,
    work_cache_enabled: bool,
    cleanup_cache_enabled: bool,
    construct_work: Option<WorkCache<'gc>>,
    script_work: Option<WorkCache<'gc>>,
}

impl<'gc> OrphanManager<'gc> {
    fn orphans_mut(&mut self) -> &mut Vec<DisplayObjectWeak<'gc>> {
        Rc::make_mut(&mut self.orphans)
    }

    /// Adds a `MovieClip` to the orphan list. In AVM2, movies advance their
    /// frames even when they are not on a display list. Unfortunately,
    /// multiple SWFS rely on this behavior, so we need to match Flash's
    /// behavior. This should not be called manually - `movie_clip` will
    /// call it when necessary.
    pub fn add_orphan_obj(&mut self, dobj: DisplayObject<'gc>) {
        // A clip may already occur in the list while parented. Detaching it
        // must wake even a cached pass which omitted it before the detach.
        invalidate_orphan_work(true, true);
        // Note: comparing pointers is correct because GcWeak keeps its allocation alive,
        // so the pointers can't overlap by accident.
        if self
            .orphans
            .iter()
            .all(|d| !std::ptr::eq(d.as_ptr(), dobj.as_ptr()))
        {
            self.orphans_mut().push(dobj.downgrade());
            invalidate_orphan_cleanup();
            self.added_since_update = true;
            self.clear_work_lists();
        }
    }

    fn snapshot(context: &mut UpdateContext<'gc>) -> Rc<Vec<DisplayObjectWeak<'gc>>> {
        // Clone the Rc before iterating over it. Any modifications must go through
        // `Rc::make_mut` in `orphan_objects_mut`, which will leave this `Rc` unmodified.
        // This ensures that any orphan additions/removals done by `f` will not affect
        // the iteration in this method.
        let orphan_objs: Rc<_> = context.orphan_manager.orphans.clone();

        if context.orphan_manager.scan_gc_debt_enabled
            || (context.orphan_manager.adaptive_gc_pacing
                && orphan_objs.len() >= ORPHAN_GC_PACING_THRESHOLD)
        {
            let work = orphan_objs
                .len()
                .saturating_mul(std::mem::size_of::<DisplayObjectWeak<'gc>>());
            // Charge lifecycle exposures, including cached quiet passes, so
            // filtering does not delay collection of newly abandoned objects.
            // Bound the extra work requested at a Player::update boundary.
            // No collection runs inside callbacks or lifecycle iteration.
            context.orphan_manager.scan_gc_debt = context
                .orphan_manager
                .scan_gc_debt
                .saturating_add(work)
                .min(MAX_SCAN_GC_DEBT);
        }

        orphan_objs
    }

    pub fn each_orphan_obj(
        context: &mut UpdateContext<'gc>,
        mut f: impl FnMut(DisplayObject<'gc>, &mut UpdateContext<'gc>),
    ) {
        let orphan_objs = Self::snapshot(context);
        if let Some(profile) = &context.avm2.profiler {
            profile
                .borrow_mut()
                .record_orphan_scan(orphan_objs.len(), orphan_objs.len());
        }
        for orphan in orphan_objs.iter() {
            if let Some(dobj) = valid_orphan(*orphan, context.gc()) {
                f(dobj, context);
            }
        }
    }

    /// Keep concrete object types through the hot lifecycle calls. Converting
    /// to DisplayObject before each callback repeats type dispatch in parent(),
    /// the work-summary checks, and the actual lifecycle implementation.
    fn each_phase<P: OrphanPhase<'gc>>(context: &mut UpdateContext<'gc>, phase: &mut P) {
        let orphan_objs = Self::snapshot(context);
        let kind = P::work_kind().filter(|kind| Self::cache_enabled(context, *kind));
        let mut visited = 0;
        if let Some(kind) = kind {
            let revision = kind.revision();
            let cached = Self::work_cache(context, kind)
                .as_ref()
                .filter(|cache| cache.revision == Some(revision))
                .map(|cache| cache.candidates.clone());
            if let Some(profile) = &context.avm2.profiler {
                profile.borrow_mut().record_orphan_work_cache(
                    cached.is_some(),
                    if cached.is_none() {
                        orphan_objs.len()
                    } else {
                        0
                    },
                );
            }
            if let Some(candidates) = cached {
                let mut next = 0;
                for (index, orphan) in candidates.iter() {
                    if kind.revision() != revision {
                        break;
                    }
                    visit_weak(*orphan, phase, context);
                    visited += 1;
                    next = index + 1;
                }
                if kind.revision() != revision {
                    // A callback may wake an omitted object, including one between
                    // cached candidates. Resume the original snapshot's suffix;
                    // never revisit earlier entries or include later additions.
                    if let Some(profile) = &context.avm2.profiler {
                        profile
                            .borrow_mut()
                            .record_orphan_work_fallback(orphan_objs.len() - next);
                    }
                    for orphan in &orphan_objs[next..] {
                        visit_weak(*orphan, phase, context);
                        visited += 1;
                    }
                }
            } else {
                // Rebuild during the ordinary pass, never in a separate scan.
                // Frequent invalidations must not double the weak upgrades.
                let old = Self::work_cache(context, kind).take();
                let mut candidates = old
                    .and_then(|cache| Rc::try_unwrap(cache.candidates).ok())
                    .unwrap_or_default();
                candidates.clear();
                for (index, orphan) in orphan_objs.iter().copied().enumerate() {
                    if visit_work(orphan, kind, phase, context) {
                        candidates.push((index, orphan));
                    }
                    visited += 1;
                }
                let unchanged = kind.revision() == revision
                    && Rc::ptr_eq(&orphan_objs, &context.orphan_manager.orphans);
                let cache = Self::work_cache(context, kind);
                // A nested pass may already have published a newer valid list.
                if unchanged || cache.is_none() {
                    *cache = Some(WorkCache {
                        revision: unchanged.then_some(revision),
                        candidates: Rc::new(candidates),
                    });
                }
            }
        } else {
            for orphan in orphan_objs.iter() {
                visit_weak(*orphan, phase, context);
                visited += 1;
            }
        }
        if let Some(profile) = &context.avm2.profiler {
            profile
                .borrow_mut()
                .record_orphan_scan(orphan_objs.len(), visited);
        }
    }

    fn cache_enabled(context: &UpdateContext<'gc>, kind: WorkKind) -> bool {
        context.orphan_manager.work_cache_enabled
            && match kind {
                WorkKind::Construct => context.avm2.timeline_construct_cache_enabled,
                WorkKind::Scripts => context.avm2.timeline_script_cache_enabled,
            }
    }

    fn work_cache<'a>(
        context: &'a mut UpdateContext<'gc>,
        kind: WorkKind,
    ) -> &'a mut Option<WorkCache<'gc>> {
        match kind {
            WorkKind::Construct => &mut context.orphan_manager.construct_work,
            WorkKind::Scripts => &mut context.orphan_manager.script_work,
        }
    }

    fn clear_work_lists(&mut self) {
        self.construct_work = None;
        self.script_work = None;
    }

    pub(crate) fn enter_frame(context: &mut UpdateContext<'gc>) {
        Self::each_phase(context, &mut Enter);
    }

    pub(crate) fn construct_frame(context: &mut UpdateContext<'gc>) {
        Self::each_phase(context, &mut Construct);
    }

    pub(crate) fn run_frame_scripts(context: &mut UpdateContext<'gc>) {
        Self::each_phase(context, &mut Scripts);
    }

    pub(crate) fn take_scan_gc_debt(&mut self) -> usize {
        let debt = std::mem::take(&mut self.scan_gc_debt);
        let added = std::mem::take(&mut self.added_since_update);
        if self.scan_gc_debt_enabled
            || (self.adaptive_gc_pacing
                && added
                && self.orphans.len() >= ORPHAN_GC_PACING_THRESHOLD)
        {
            debt
        } else {
            0
        }
    }

    /// Called at the end of `run_all_phases_avm2` - removes any movies
    /// that have been garbage collected, or are no longer orphans
    /// (they've since acquired a parent).
    pub(crate) fn cleanup(context: &mut UpdateContext<'gc>) -> usize {
        let revision = ORPHAN_CLEANUP_REVISION.load(Ordering::Relaxed);
        let skip = context.orphan_manager.cleanup_cache_enabled
            && context.orphan_cleanup_revision == Some(revision);
        let inspected = if skip {
            0
        } else {
            let inspected = context.orphan_manager.cleanup_dead_orphans(context.gc());
            context.orphan_cleanup_revision = Some(revision);
            inspected
        };
        if let Some(profile) = &context.avm2.profiler {
            profile.borrow_mut().record_orphan_cleanup(skip, inspected);
        }
        inspected
    }

    pub fn cleanup_dead_orphans(&mut self, mc: &Mutation<'gc>) -> usize {
        let previous_len = self.orphans.len();
        let mut extra_check = 0;
        // Nested gotos may clean up while an outer lifecycle pass holds a
        // snapshot. Avoid cloning that entire list when nothing can be removed.
        // Upgrading weak pointers here does not run scripts or mutate the list.
        if Rc::strong_count(&self.orphans) > 1 {
            let Some(first_removed) = self.orphans.iter().position(|d| !retain_orphan(*d, mc))
            else {
                return previous_len;
            };
            extra_check = 1;
            // No callbacks or collection can invalidate the already checked
            // prefix. Avoid upgrading those weak pointers a second time.
            let mut index = 0;
            self.orphans_mut().retain(|d| {
                let keep = index < first_removed || retain_orphan(*d, mc);
                index += 1;
                keep
            });
        } else {
            self.orphans_mut().retain(|d| retain_orphan(*d, mc));
        }
        if self.orphans.len() != previous_len {
            self.clear_work_lists();
        }
        previous_len + extra_check
    }
}

impl<'gc> Default for OrphanManager<'gc> {
    fn default() -> Self {
        Self {
            orphans: Rc::new(Vec::new()),
            scan_gc_debt_enabled: std::env::var_os("TRIMUI_TEST_ORPHAN_GC_DEBT").is_some(),
            adaptive_gc_pacing: std::env::var_os("TRIMUI_DISABLE_ORPHAN_GC_PACING").is_none(),
            added_since_update: false,
            scan_gc_debt: 0,
            work_cache_enabled: std::env::var_os("TRIMUI_DISABLE_ORPHAN_WORK_CACHE").is_none(),
            cleanup_cache_enabled: std::env::var_os("TRIMUI_DISABLE_ORPHAN_CLEANUP_CACHE")
                .is_none(),
            construct_work: None,
            script_work: None,
        }
    }
}

/// Run and classify an entry with the same weak upgrade during a cache rebuild.
fn visit_work<'gc, P: OrphanPhase<'gc>>(
    object: DisplayObjectWeak<'gc>,
    kind: WorkKind,
    phase: &mut P,
    context: &mut UpdateContext<'gc>,
) -> bool {
    if let DisplayObjectWeak::MovieClip(weak) = object {
        let Some(clip) = weak.upgrade(context.gc()) else {
            return false;
        };
        let active = match kind {
            WorkKind::Construct => clip.may_have_construct_frame_work(),
            WorkKind::Scripts => clip.may_have_frame_script_work(),
        };
        if active {
            visit_phase(Some(clip), phase, context);
        }
        active
    } else if let DisplayObjectWeak::LoaderDisplay(weak) = object {
        let Some(loader) = weak.upgrade(context.gc()) else {
            return false;
        };
        let active = match kind {
            WorkKind::Construct => loader.may_have_construct_frame_work(),
            WorkKind::Scripts => loader.may_have_frame_script_work(),
        };
        if active {
            visit_phase(Some(loader), phase, context);
        }
        active
    } else {
        // Bitmap has no construction or frame-script work.
        false
    }
}

fn visit_weak<'gc, P: OrphanPhase<'gc>>(
    object: DisplayObjectWeak<'gc>,
    phase: &mut P,
    context: &mut UpdateContext<'gc>,
) {
    match object {
        DisplayObjectWeak::MovieClip(weak) => {
            visit_phase(weak.upgrade(context.gc()), phase, context)
        }
        DisplayObjectWeak::LoaderDisplay(weak) => {
            visit_phase(weak.upgrade(context.gc()), phase, context)
        }
        DisplayObjectWeak::Bitmap(weak) => visit_phase(weak.upgrade(context.gc()), phase, context),
    }
}

#[inline]
fn visit_phase<'gc, T: TDisplayObject<'gc>, P: OrphanPhase<'gc>>(
    object: Option<T>,
    phase: &mut P,
    context: &mut UpdateContext<'gc>,
) {
    if let Some(object) = object
        && object.parent().is_none()
    {
        phase.run(object, context);
    }
}

/// If the provided `DisplayObjectWeak` should have frames run, returns
/// Some(clip) with an upgraded `MovieClip`.
/// If this returns `None`, the entry should be removed from the orphan list.
fn valid_orphan<'gc>(
    dobj: DisplayObjectWeak<'gc>,
    mc: &Mutation<'gc>,
) -> Option<DisplayObject<'gc>> {
    dobj.upgrade(mc).filter(|dobj| dobj.parent().is_none())
}

// Timeline-removed clips remain until the end of the lifecycle pass so that
// their frame script sees parent == null. Script-placed clips remain until
// reparented or collected. Keep this predicate free of callbacks and mutation.
#[inline]
fn retain_orphan<'gc>(object: DisplayObjectWeak<'gc>, mc: &Mutation<'gc>) -> bool {
    #[inline]
    fn retained<'gc, T: TDisplayObject<'gc>>(object: Option<T>) -> bool {
        object.is_some_and(|object| object.parent().is_none() && object.placed_by_avm2_script())
    }
    match object {
        DisplayObjectWeak::MovieClip(weak) => retained(weak.upgrade(mc)),
        DisplayObjectWeak::LoaderDisplay(weak) => retained(weak.upgrade(mc)),
        DisplayObjectWeak::Bitmap(weak) => retained(weak.upgrade(mc)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display_object::MovieClip;
    use crate::tag_utils::SwfMovie;
    use std::sync::Arc;

    #[test]
    fn loader_work_cache_wakes_for_added_children_and_pending_scripts() {
        use crate::avm2::Activation;
        use crate::display_object::{LoaderDisplay, TDisplayObjectContainer};
        use crate::player::PlayerBuilder;

        struct Visit(Vec<usize>);
        impl<'gc> OrphanPhase<'gc> for Visit {
            fn work_kind() -> Option<WorkKind> { Some(WorkKind::Scripts) }
            fn run<T: TDisplayObject<'gc>>(&mut self, object: T, _: &mut UpdateContext<'gc>) {
                self.0.push(object.as_ptr() as usize);
            }
        }
        PlayerBuilder::new().build().lock().unwrap()
            .mutate_with_update_context(|context| {
                *context.orphan_manager = OrphanManager::default();
                let movie = context.root_swf.clone();
                let loader = LoaderDisplay::empty(&mut Activation::from_nothing(context), movie.clone());
                assert!(!loader.may_have_construct_frame_work());
                assert!(!loader.may_have_frame_script_work());
                let mut visits = Visit(Vec::new());
                OrphanManager::each_phase(context, &mut visits);
                assert!(visits.0.is_empty());

                let child = MovieClip::new(movie, context.gc());
                child.set_has_pending_script(true);
                loader.replace_at_depth(context, child.into(), 1);
                assert!(loader.may_have_construct_frame_work());
                assert!(loader.may_have_frame_script_work());
                OrphanManager::each_phase(context, &mut visits);
                assert_eq!(visits.0, [loader.as_ptr() as usize]);

                child.set_has_pending_script(false);
                // Rebuild a quiet list, then wake its previously omitted loader.
                context.orphan_manager.clear_work_lists();
                visits.0.clear();
                OrphanManager::each_phase(context, &mut visits);
                assert!(visits.0.is_empty());
                child.set_has_pending_script(true);
                OrphanManager::each_phase(context, &mut visits);
                assert_eq!(visits.0, [loader.as_ptr() as usize]);
            });
    }

    #[test]
    fn cached_cleanup_observes_additions_parent_changes_and_placement_flags() {
        use crate::player::PlayerBuilder;
        for enabled in [false, true] {
            PlayerBuilder::new()
                .build()
                .lock()
                .unwrap()
                .mutate_with_update_context(|context| {
                    context.orphan_manager.cleanup_cache_enabled = enabled;
                    let clip = MovieClip::new(context.root_swf.clone(), context.gc());
                    clip.set_placed_by_avm2_script(true);
                    context.orphan_manager.add_orphan_obj(clip.into());
                    OrphanManager::cleanup(context);
                    OrphanManager::cleanup(context);
                    assert_eq!(context.orphan_manager.orphans.len(), 1);

                    // A RemoveObject-style orphan must still disappear at the next
                    // cleanup, including while an outer traversal owns a snapshot.
                    let removed = MovieClip::new(context.root_swf.clone(), context.gc());
                    context.orphan_manager.add_orphan_obj(removed.into());
                    let snapshot = context.orphan_manager.orphans.clone();
                    OrphanManager::cleanup(context);
                    assert_eq!(context.orphan_manager.orphans.len(), 1);
                    assert_eq!(snapshot.len(), 2);

                    clip.set_parent(context, Some(context.stage.into()));
                    OrphanManager::cleanup(context);
                    assert!(context.orphan_manager.orphans.is_empty());

                    clip.set_parent(context, None);
                    context.orphan_manager.add_orphan_obj(clip.into());
                    OrphanManager::cleanup(context);
                    assert_eq!(context.orphan_manager.orphans.len(), 1);
                    clip.set_placed_by_avm2_script(false);
                    OrphanManager::cleanup(context);
                    assert!(context.orphan_manager.orphans.is_empty());

                clip.set_placed_by_avm2_script(true);
                context.orphan_manager.add_orphan_obj(clip.into());
                OrphanManager::cleanup(context);
                clip.replace_with_movie(context, None, false, None);
                OrphanManager::cleanup(context);
                assert!(context.orphan_manager.orphans.is_empty());
                });
        }
    }

    #[test]
    fn filtered_pass_resumes_original_suffix_after_nested_mutations() {
        use crate::player::PlayerBuilder;

        struct ScriptsWithMutation<'gc> {
            seen: Vec<usize>,
            change: Option<(
                MovieClip<'gc>,
                MovieClip<'gc>,
                MovieClip<'gc>,
                MovieClip<'gc>,
            )>,
        }
        impl<'gc> OrphanPhase<'gc> for ScriptsWithMutation<'gc> {
            fn work_kind() -> Option<WorkKind> {
                Some(WorkKind::Scripts)
            }
            fn run<T: TDisplayObject<'gc>>(&mut self, object: T, context: &mut UpdateContext<'gc>) {
                if !object.may_have_frame_script_work() {
                    return;
                }
                self.seen.push(object.as_ptr() as usize);
                object
                    .into()
                    .as_movie_clip()
                    .unwrap()
                    .set_has_pending_script(false);
                if let Some((earlier, later, removed, added)) = self.change.take() {
                    earlier.set_has_pending_script(true);
                    later.set_has_pending_script(true);
                    removed.set_parent(context, Some(context.stage.into()));
                    context
                        .orphan_manager
                        .cleanup_dead_orphans(context.gc_context);
                    added.set_has_pending_script(true);
                    context.orphan_manager.add_orphan_obj(added.into());
                    OrphanManager::construct_frame(context);
                }
            }
        }
        for enabled in [false, true] {
            PlayerBuilder::new()
                .build()
                .lock()
                .unwrap()
                .mutate_with_update_context(|context| {
                    *context.orphan_manager = OrphanManager {
                        work_cache_enabled: enabled,
                        ..Default::default()
                    };
                    let clips: Vec<_> = (0..6)
                        .map(|_| {
                            let clip = MovieClip::new(context.root_swf.clone(), context.gc());
                            clip.set_placed_by_avm2_script(true);
                            clip
                        })
                        .collect();
                    for clip in &clips[..5] {
                        context.orphan_manager.add_orphan_obj((*clip).into());
                    }
                    clips[1].set_has_pending_script(true);
                    clips[3].set_has_pending_script(true);
                    // Prime a stable list, then re-arm retained candidates.
                    // The mutating pass must exercise the cache-hit suffix
                    // fallback, not only the full rebuild path.
                    OrphanManager::each_phase(
                        context,
                        &mut ScriptsWithMutation {
                            seen: Vec::new(),
                            change: None,
                        },
                    );
                    clips[1].set_has_pending_script(true);
                    clips[3].set_has_pending_script(true);
                    let mut phase = ScriptsWithMutation {
                        seen: Vec::new(),
                        change: Some((clips[0], clips[2], clips[3], clips[5])),
                    };
                    OrphanManager::each_phase(context, &mut phase);
                    assert_eq!(
                        phase.seen,
                        [clips[1].as_ptr() as usize, clips[2].as_ptr() as usize]
                    );
                    phase.seen.clear();
                    OrphanManager::each_phase(context, &mut phase);
                    assert_eq!(
                        phase.seen,
                        [clips[0].as_ptr() as usize, clips[5].as_ptr() as usize]
                    );
                });
        }
    }

    #[test]
    fn rebuild_does_not_publish_indices_from_a_cleaned_up_snapshot() {
        use crate::player::PlayerBuilder;

        struct Cleanup<'gc>(Option<MovieClip<'gc>>);
        impl<'gc> OrphanPhase<'gc> for Cleanup<'gc> {
            fn work_kind() -> Option<WorkKind> {
                Some(WorkKind::Scripts)
            }
            fn run<T: TDisplayObject<'gc>>(&mut self, _: T, context: &mut UpdateContext<'gc>) {
                if let Some(removed) = self.0.take() {
                    // Parent changes/cleanup can change canonical indices
                    // without waking an omitted root or changing its revision.
                    removed.set_parent(context, Some(context.stage.into()));
                    context.orphan_manager.cleanup_dead_orphans(context.gc());
                }
            }
        }
        PlayerBuilder::new()
            .build()
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                let clips: Vec<_> = (0..3)
                    .map(|_| {
                        let clip = MovieClip::new(context.root_swf.clone(), context.gc());
                        clip.set_placed_by_avm2_script(true);
                        clip.set_has_pending_script(true);
                        context.orphan_manager.add_orphan_obj(clip.into());
                        clip
                    })
                    .collect();
                OrphanManager::each_phase(context, &mut Cleanup(Some(clips[1])));
                assert_eq!(context.orphan_manager.orphans.len(), 2);
                assert!(
                    context
                        .orphan_manager
                        .script_work
                        .as_ref()
                        .unwrap()
                        .revision
                        .is_none()
                );
            });
    }

    #[test]
    fn typed_phases_preserve_mixed_object_order_during_nested_mutations() {
        use crate::avm2::Activation;
        use crate::display_object::Bitmap;
        use crate::display_object::LoaderDisplay;
        use crate::player::PlayerBuilder;

        struct Visit<'gc> {
            seen: Vec<usize>,
            change: Option<(MovieClip<'gc>, MovieClip<'gc>)>,
        }
        impl<'gc> OrphanPhase<'gc> for Visit<'gc> {
            fn run<T: TDisplayObject<'gc>>(&mut self, object: T, context: &mut UpdateContext<'gc>) {
                self.seen.push(object.as_ptr() as usize);
                if let Some((removed, added)) = self.change.take() {
                    removed.set_parent(context, Some(context.stage.into()));
                    context
                        .orphan_manager
                        .cleanup_dead_orphans(context.gc_context);
                    context.orphan_manager.add_orphan_obj(added.into());
                    OrphanManager::construct_frame(context);
                }
            }
        }

        PlayerBuilder::new()
            .build()
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                *context.orphan_manager = OrphanManager::default();
                let first = MovieClip::new(context.root_swf.clone(), context.gc());
                first.set_placed_by_avm2_script(true);
                context.orphan_manager.add_orphan_obj(first.into());
                let movie = context.root_swf.clone();
                let loader =
                    LoaderDisplay::empty(&mut Activation::from_nothing(context), movie.clone());
                let bitmap = Bitmap::new(
                    context.gc(),
                    0,
                    ruffle_render::bitmap::Bitmap::new(
                        1,
                        1,
                        ruffle_render::bitmap::BitmapFormat::Rgba,
                        vec![0; 4],
                    ),
                    movie.clone(),
                );
                bitmap.set_placed_by_avm2_script(true);
                context.orphan_manager.add_orphan_obj(bitmap.into());
                let removed = MovieClip::new(movie.clone(), context.gc());
                removed.set_placed_by_avm2_script(true);
                context.orphan_manager.add_orphan_obj(removed.into());
                let added = MovieClip::new(movie, context.gc());
                added.set_placed_by_avm2_script(true);

                let expected = vec![
                    first.as_ptr() as usize,
                    loader.as_ptr() as usize,
                    bitmap.as_ptr() as usize,
                ];
                let mut visit = Visit {
                    seen: Vec::new(),
                    change: Some((removed, added)),
                };
                OrphanManager::each_phase(context, &mut visit);
                assert_eq!(visit.seen, expected);
                visit.seen.clear();
                context.orphan_manager.add_orphan_obj(first.into());
                OrphanManager::each_phase(context, &mut visit);
                let mut expected = expected;
                expected.push(added.as_ptr() as usize);
                assert_eq!(visit.seen, expected);
            });
    }

    #[test]
    fn adaptive_pacing_requires_large_list_and_new_entries_and_bounds_work() {
        use crate::player::PlayerBuilder;
        PlayerBuilder::new()
            .build()
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                *context.orphan_manager = OrphanManager {
                    adaptive_gc_pacing: true,
                    scan_gc_debt_enabled: false,
                    ..Default::default()
                };
                let mut clips = Vec::new();
                for _ in 0..ORPHAN_GC_PACING_THRESHOLD - 1 {
                    let clip = MovieClip::new(context.root_swf.clone(), context.gc());
                    clip.set_placed_by_avm2_script(true);
                    context.orphan_manager.add_orphan_obj(clip.into());
                    clips.push(clip);
                }
                OrphanManager::each_orphan_obj(context, |_, _| {});
                assert_eq!(context.orphan_manager.take_scan_gc_debt(), 0);
                let clip = MovieClip::new(context.root_swf.clone(), context.gc());
                clip.set_placed_by_avm2_script(true);
                context.orphan_manager.add_orphan_obj(clip.into());
                clips.push(clip);
                for _ in 0..100 {
                    OrphanManager::each_orphan_obj(context, |_, _| {});
                }
                assert_eq!(context.orphan_manager.take_scan_gc_debt(), MAX_SCAN_GC_DEBT);
                // A large but stable reachable list must not force another GC.
                context.orphan_manager.add_orphan_obj(clip.into());
                OrphanManager::each_orphan_obj(context, |_, _| {});
                assert_eq!(context.orphan_manager.take_scan_gc_debt(), 0);
                let added = MovieClip::new(context.root_swf.clone(), context.gc());
                added.set_placed_by_avm2_script(true);
                context.orphan_manager.add_orphan_obj(added.into());
                OrphanManager::each_orphan_obj(context, |_, _| {});
                assert!(context.orphan_manager.take_scan_gc_debt() > 0);

                let added = MovieClip::new(context.root_swf.clone(), context.gc());
                context.orphan_manager.add_orphan_obj(added.into());
                OrphanManager::each_orphan_obj(context, |_, _| {});
                for clip in clips {
                    clip.set_parent(context, Some(context.stage.into()));
                }
                context
                    .orphan_manager
                    .cleanup_dead_orphans(context.gc_context);
                assert_eq!(context.orphan_manager.take_scan_gc_debt(), 0);
            });
    }

    #[test]
    fn shared_cleanup_reuses_unchanged_list_and_preserves_removed_entry_snapshot() {
        gc_arena::arena::rootless_mutate(|mc| {
            let movie = Arc::new(SwfMovie::empty(10, None));
            let kept = MovieClip::new(movie.clone(), mc);
            kept.set_placed_by_avm2_script(true);
            let removed = MovieClip::new(movie, mc);
            let mut manager = OrphanManager::default();
            manager.add_orphan_obj(kept.into());
            let snapshot = manager.orphans.clone();
            manager.cleanup_dead_orphans(mc);
            assert!(Rc::ptr_eq(&snapshot, &manager.orphans));

            manager.add_orphan_obj(removed.into());
            let snapshot = manager.orphans.clone();
            manager.cleanup_dead_orphans(mc);
            assert!(!Rc::ptr_eq(&snapshot, &manager.orphans));
            assert_eq!(snapshot.len(), 2);
            assert_eq!(manager.orphans.len(), 1);
            assert!(std::ptr::eq(manager.orphans[0].as_ptr(), kept.as_ptr()));

            // The outer pass keeps its original iteration order, including the
            // timeline-removed object, until its snapshot is released.
            assert!(std::ptr::eq(snapshot[0].as_ptr(), kept.as_ptr()));
            assert!(std::ptr::eq(snapshot[1].as_ptr(), removed.as_ptr()));
        });
    }

    #[test]
    fn collection_preserves_reachable_orphan_and_releases_weak_only_orphan() {
        let mut arena =
            gc_arena::Arena::<gc_arena::Rootable![(OrphanManager<'_>, MovieClip<'_>)]>::new(|mc| {
                let movie = Arc::new(SwfMovie::empty(10, None));
                let kept = MovieClip::new(movie.clone(), mc);
                let garbage = MovieClip::new(movie, mc);
                kept.set_placed_by_avm2_script(true);
                garbage.set_placed_by_avm2_script(true);
                let mut manager = OrphanManager::default();
                manager.add_orphan_obj(kept.into());
                manager.add_orphan_obj(garbage.into());
                manager.script_work = Some(WorkCache {
                    revision: None,
                    candidates: Rc::new(vec![
                        (0, DisplayObject::from(kept).downgrade()),
                        (1, DisplayObject::from(garbage).downgrade()),
                    ]),
                });
                (manager, kept)
            });
        arena.finish_cycle();
        arena.mutate_root(|mc, (manager, kept)| {
            assert!(manager.orphans[0].upgrade(mc).is_some());
            assert!(manager.orphans[1].upgrade(mc).is_none());
            let snapshot = manager.orphans.clone();
            manager.cleanup_dead_orphans(mc);
            assert!(manager.script_work.is_none());
            assert_eq!(manager.orphans.len(), 1);
            assert_eq!(snapshot.len(), 2);
            assert!(std::ptr::eq(manager.orphans[0].as_ptr(), kept.as_ptr()));
        });
    }
}
