use super::*;
use crate::avm2::test_utils::frame_marker_script as script;
use crate::display_object::loader_display::LoaderDisplay;
use crate::player::PlayerBuilder;
use crate::string::AvmString;

fn player() -> std::sync::Arc<std::sync::Mutex<crate::Player>> {
    let mut bytes = Vec::new();
    swf::write_swf(
        &swf::Header {
            compression: swf::Compression::None,
            version: 10,
            stage_size: swf::Rectangle::default(),
            frame_rate: swf::Fixed8::from_f32(30.0),
            num_frames: 1,
        },
        &[
            swf::Tag::FileAttributes(swf::FileAttributes::IS_ACTION_SCRIPT_3),
            swf::Tag::ShowFrame,
        ],
        &mut bytes,
    )
    .unwrap();
    PlayerBuilder::new()
        .with_movie(
            SwfMovie::from_data(&bytes, "file:///script-cache-test.swf".into(), None).unwrap(),
        )
        .build()
}

fn clip<'gc>(context: &mut UpdateContext<'gc>) -> MovieClip<'gc> {
    let clip = MovieClip::new(context.root_swf.clone(), context.gc());
    let object = Avm2StageObject::for_display_object(
        context.gc(),
        clip.into(),
        context.avm2.classes().movieclip,
    );
    clip.set_object2(context, object);
    clip.0.current_frame.set(1);
    clip.0.queued_script_frame.set(1);
    clip.set_initialized();
    clip
}

fn set<'gc>(
    context: &mut UpdateContext<'gc>,
    clip: MovieClip<'gc>,
    name: &'static str,
    value: Avm2Value<'gc>,
) {
    let mut activation = Avm2Activation::from_nothing(context);
    Avm2Value::from(clip.object2().unwrap())
        .set_public_property(
            AvmString::new_utf8(activation.gc(), name),
            value,
            &mut activation,
        )
        .unwrap();
}

fn marker<'gc>(context: &mut UpdateContext<'gc>, clip: MovieClip<'gc>) -> i32 {
    let mut activation = Avm2Activation::from_nothing(context);
    Avm2Value::from(clip.object2().unwrap())
        .get_public_property(
            AvmString::new_utf8(activation.gc(), "marker"),
            &mut activation,
        )
        .unwrap()
        .as_i32()
}

#[test]
fn script_registration_reparenting_and_removal_invalidate_negative_ancestors() {
    player()
        .lock()
        .unwrap()
        .mutate_with_update_context(|context| {
            let parent = clip(context);
            let mut branch = clip(context);
            let child = clip(context);
            branch.replace_at_depth(context, child.into(), 1);
            parent.replace_at_depth(context, branch.into(), 1);
            assert!(!parent.may_have_frame_script_work());
            let callable = script(context, 1, false);
            child.register_frame_script(1, Some(callable), context);
            parent.run_frame_scripts_if_needed(context);
            assert_eq!(marker(context, child), 1);

            child.register_frame_script(1, None, context);
            assert!(!parent.may_have_frame_script_work());
            let scripted = clip(context);
            let callable = script(context, 2, false);
            scripted.register_frame_script(1, Some(callable), context);
            branch.replace_at_depth(context, scripted.into(), 2);
            parent.run_frame_scripts_if_needed(context);
            assert_eq!(marker(context, scripted), 2);

            let destination = clip(context);
            assert!(!destination.may_have_frame_script_work());
            branch.remove_child(context, scripted.into());
            assert!(!parent.may_have_frame_script_work());
            destination.replace_at_depth(context, scripted.into(), 1);
            assert!(destination.may_have_frame_script_work());
            scripted.register_frame_script(1, None, context);
            assert!(!destination.may_have_frame_script_work());
        });
}

#[test]
fn repeated_construct_does_not_reexecute_but_same_frame_replacement_does() {
    player()
        .lock()
        .unwrap()
        .mutate_with_update_context(|context| {
            let clip = clip(context);
            let callable = script(context, 1, false);
            *context.frame_phase = FramePhase::Construct;
            clip.register_frame_script(1, Some(callable), context);
            clip.construct_frame(context);
            clip.run_frame_scripts_if_needed(context);
            assert_eq!(marker(context, clip), 1);
            set(context, clip, "marker", 0.into());
            clip.construct_frame(context);
            assert!(clip.has_pending_script());
            clip.run_frame_scripts_if_needed(context);
            assert_eq!(marker(context, clip), 0);
            let replacement = script(context, 2, false);
            clip.register_frame_script(1, Some(replacement), context);
            clip.run_frame_scripts_if_needed(context);
            assert_eq!(marker(context, clip), 2);
        });
}

#[test]
fn nested_goto_runs_dynamically_replaced_script_cleanup_with_and_without_cache() {
    for enabled in [false, true] {
        player()
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                context.avm2.timeline_script_cache_enabled = enabled;
                let clip = clip(context);
                let stage = context.stage;
                stage.replace_at_depth(context, clip.into(), 1);
                let replacement = script(context, 2, false);
                set(context, clip, "replacement", replacement.into());
                let callable = script(context, 1, true);
                clip.register_frame_script(1, Some(callable), context);
                clip.goto_frame(context, 1, true);
                // Nested gotos leave newly registered scripts for the outer
                // frame's cleanup, rather than immediately running cleanup.
                assert_eq!(marker(context, clip), 1);
                assert_eq!(context.frame_script_cleanup_queue.len(), 1);
                crate::frame_lifecycle::run_all_phases_avm2(context);
                assert_eq!(marker(context, clip), 2);
                assert!(context.frame_script_cleanup_queue.is_empty());
                assert!(
                    !clip
                        .0
                        .contains_flag(MovieClipFlags::EXECUTING_AVM2_FRAME_SCRIPT)
                );
            });
    }
}

#[test]
fn stale_local_script_preserves_queued_goto_and_loader_remains_conservative() {
    player()
        .lock()
        .unwrap()
        .mutate_with_update_context(|context| {
            let clip = clip(context);
            clip.set_last_queued_script_frame(Some(1));
            clip.set_has_pending_script(true);
            assert!(!clip.may_have_frame_script_work());
            // Model a script that removes itself before asking for a deferred goto.
            clip.0
                .set_flag(MovieClipFlags::EXECUTING_AVM2_FRAME_SCRIPT, true);
            clip.goto_frame(context, 1, true);
            assert!(clip.may_have_frame_script_work());
            clip.0
                .set_flag(MovieClipFlags::EXECUTING_AVM2_FRAME_SCRIPT, false);
            clip.run_frame_scripts_if_needed(context);
            assert!(clip.0.queued_goto_frame.get().is_none());
            let movie = context.root_swf.clone();
            let mut activation = Avm2Activation::from_nothing(context);
            let loader = LoaderDisplay::empty(&mut activation, movie);
            assert!(loader.may_have_frame_script_work());
            let button =
                crate::display_object::avm2_button::Avm2Button::empty_button(activation.context);
            assert!(button.may_have_frame_script_work());
        });
}

#[test]
fn original_render_snapshot_keeps_removed_script_child_in_execution_order() {
    player()
        .lock()
        .unwrap()
        .mutate_with_update_context(|context| {
            let mut parent = clip(context);
            let first = clip(context);
            let second = clip(context);
            parent.replace_at_depth(context, first.into(), 1);
            parent.replace_at_depth(context, second.into(), 2);
            assert!(!parent.may_have_frame_script_work());
            let snapshot = parent.iter_render_list();
            parent.remove_child(context, second.into());
            let callable = script(context, 2, false);
            second.register_frame_script(1, Some(callable), context);
            for child in snapshot {
                child.run_frame_scripts_if_needed(context);
            }
            assert_eq!(marker(context, second), 2);
            assert!(!parent.may_have_frame_script_work());
        });
}
