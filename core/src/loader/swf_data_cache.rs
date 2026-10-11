//! Per-player weak interning of immutable SWF payloads, separate from VM state.
use crate::tag_utils::SwfMovie;
use fnv::FnvHasher;
use std::hash::Hasher;
use std::sync::{Arc, Weak};

const MAX_ENTRIES: usize = 256;

struct Entry {
    fingerprint: u64,
    length: usize,
    data: Weak<Vec<u8>>,
}

#[derive(Default)]
pub(super) struct MovieDataCache {
    // LRU metadata only: unloaded payloads are never kept alive by this cache.
    entries: Vec<Entry>,
}

impl MovieDataCache {
    pub(super) fn share(&mut self, movie: &mut SwfMovie) {
        if movie.data().is_empty() {
            return;
        }
        self.entries.retain(|entry| entry.data.strong_count() > 0);
        let mut hasher = FnvHasher::default();
        hasher.write(movie.data());
        let fingerprint = hasher.finish();
        let length = movie.data().len();
        let hit = self.entries.iter().position(|entry| {
            entry.fingerprint == fingerprint
                && entry.length == length
                && entry
                    .data
                    .upgrade()
                    .is_some_and(|data| movie.reuse_shared_data(&data))
        });
        if let Some(index) = hit {
            let entry = self.entries.remove(index);
            self.entries.push(entry);
        } else {
            if self.entries.len() == MAX_ENTRIES {
                self.entries.remove(0);
            }
            self.entries.push(Entry {
                fingerprint,
                length,
                data: Arc::downgrade(&movie.shared_data()),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movie(url: &str, value: u8) -> SwfMovie {
        let header = swf::Header::default_with_swf_version(10);
        let mut bytes = Vec::new();
        swf::write_swf(
            &header,
            &[
                swf::Tag::FileAttributes(swf::FileAttributes::IS_ACTION_SCRIPT_3),
                swf::Tag::SetBackgroundColor(swf::Color {
                    r: value,
                    g: 0,
                    b: 0,
                    a: 255,
                }),
                swf::Tag::ShowFrame,
            ],
            &mut bytes,
        )
        .unwrap();
        SwfMovie::from_data(&bytes, url.into(), Some(url.into())).unwrap()
    }

    #[test]
    fn shares_avm2_bytes_across_origins_without_sharing_movie_metadata() {
        let mut cache = MovieDataCache::default();
        let mut network = movie("https://a.example/game.swf?name=network", 1);
        let mut bytes = movie("file:///?name=bytes", 1);
        bytes.set_force_avm1();
        cache.share(&mut network);
        cache.share(&mut bytes);
        assert!(Arc::ptr_eq(&network.shared_data(), &bytes.shared_data()));
        assert_ne!(network.url(), bytes.url());
        assert_ne!(network.loader_url(), bytes.loader_url());
        assert_ne!(network.parameters(), bytes.parameters());
        assert!(network.is_action_script_3());
        assert!(!bytes.is_action_script_3());
        assert_eq!(cache.entries.len(), 1);
    }

    #[test]
    fn changed_response_and_hash_collisions_do_not_reuse_bytes() {
        let mut cache = MovieDataCache::default();
        let mut original = movie("https://example/game.swf", 1);
        let mut changed = movie("https://example/game.swf", 2);
        cache.share(&mut original);
        // Simulate a hash collision, to exercise the exact-byte verification.
        let mut hasher = FnvHasher::default();
        hasher.write(changed.data());
        cache.entries[0].fingerprint = hasher.finish();
        cache.share(&mut changed);
        assert!(!Arc::ptr_eq(
            &original.shared_data(),
            &changed.shared_data()
        ));
        assert_ne!(original.data(), changed.data());
    }

    #[test]
    fn shared_avm2_payloads_keep_separate_libraries_and_application_domains() {
        let player = crate::player::PlayerBuilder::new().build();
        player
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                let mut first = movie("file:///", 1);
                let mut second = movie("file:///", 1);
                context.load_manager.share_movie_data(&mut first);
                context.load_manager.share_movie_data(&mut second);
                assert!(Arc::ptr_eq(&first.shared_data(), &second.shared_data()));
                let first = Arc::new(first);
                let second = Arc::new(second);
                let parent = context.avm2.stage_domain();
                let domain_a = crate::avm2::Domain::movie_domain(context, parent);
                let domain_b = crate::avm2::Domain::movie_domain(context, parent);
                assert!(domain_a != domain_b);
                context
                    .library
                    .library_for_movie_mut(first.clone())
                    .set_avm2_domain(domain_a);
                context
                    .library
                    .library_for_movie_mut(second.clone())
                    .set_avm2_domain(domain_b);
                assert!(
                    context
                        .library
                        .library_for_movie(first)
                        .unwrap()
                        .avm2_domain()
                        == domain_a
                );
                assert!(
                    context
                        .library
                        .library_for_movie(second)
                        .unwrap()
                        .avm2_domain()
                        == domain_b
                );
            });
    }

    #[test]
    fn cache_is_weak_and_metadata_is_bounded() {
        let mut cache = MovieDataCache::default();
        let mut first = movie("file:///first.swf", 0);
        cache.share(&mut first);
        let weak = Arc::downgrade(&first.shared_data());
        drop(first);
        assert!(weak.upgrade().is_none());
        let mut movies = Vec::new();
        // Each payload differs by an added tag; keep all movies alive to check
        // that the metadata bound applies even when nothing can be pruned.
        for size in 0..MAX_ENTRIES + 5 {
            let header = swf::Header::default_with_swf_version(8);
            let mut data = Vec::new();
            let tags: Vec<_> = (0..size).map(|_| swf::Tag::ShowFrame).collect();
            swf::write_swf(&header, &tags, &mut data).unwrap();
            let mut movie = SwfMovie::from_data(&data, "file:///test.swf".into(), None).unwrap();
            cache.share(&mut movie);
            movies.push(movie);
        }
        assert_eq!(cache.entries.len(), MAX_ENTRIES);
    }
}
