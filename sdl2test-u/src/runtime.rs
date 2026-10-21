//! Select AIR only when a local application descriptor identifies this SWF as its entry point.

use std::path::Path;

use quick_xml::{events::Event, name::ResolveResult, NsReader};
use ruffle_core::PlayerRuntime;
use url::Url;

pub fn detect_runtime(swf: &Path) -> PlayerRuntime {
    let Ok(swf) = swf.canonicalize() else {
        return PlayerRuntime::FlashPlayer;
    };
    let Some(parent) = swf.parent() else {
        return PlayerRuntime::FlashPlayer;
    };
    let stem = swf.file_stem().unwrap_or_default().to_string_lossy();

    // Packaged AIR apps use META-INF/AIR/application.xml. Also accept the
    // conventional descriptor names used by unpackaged ADL applications.
    // Walk upwards to support entry points inside a subdirectory of the app.
    for root in parent.ancestors() {
        for descriptor in [
            root.join("META-INF/AIR/application.xml"),
            root.join("application.xml"),
            root.join(format!("{stem}-app.xml")),
        ] {
            let Ok(xml) = std::fs::read_to_string(descriptor) else {
                continue;
            };
            let Some(content) = air_entry_point(&xml) else {
                continue;
            };
            // AIR treats content as a URL relative to the application root.
            // URL parsing handles escaped spaces, non-ASCII names and fragments.
            let entry = Url::from_directory_path(root)
                .ok()
                .and_then(|base| base.join(&content).ok())
                .and_then(|url| url.to_file_path().ok())
                .and_then(|path| path.canonicalize().ok());
            if entry.as_ref() == Some(&swf) {
                return PlayerRuntime::AIR;
            }
        }
    }
    PlayerRuntime::FlashPlayer
}

fn air_entry_point(xml: &str) -> Option<String> {
    let mut reader = NsReader::from_str(xml);
    let mut namespace: Option<Vec<u8>> = None;
    let mut elements = Vec::new();
    let mut content = String::new();

    loop {
        let (resolved, event) = reader.read_resolved_event().ok()?;
        match event {
            Event::Start(element) => {
                let name = element.local_name();
                let ns = match resolved {
                    ResolveResult::Bound(ns) => Some(ns.0),
                    _ => None,
                };
                if elements.is_empty() {
                    // Require the AIR namespace, not just an XML file named application.xml.
                    if namespace.is_some() || name.as_ref() != b"application" {
                        return None;
                    }
                    let ns = ns?;
                    let version = ns.strip_prefix(b"http://ns.adobe.com/air/application/")?;
                    if !version
                        .split(|&c| c == b'.')
                        .all(|part| !part.is_empty() && part.iter().all(u8::is_ascii_digit))
                    {
                        return None;
                    }
                    namespace = Some(ns.to_vec());
                }
                elements.push(if ns == namespace.as_deref() {
                    name.as_ref().to_vec()
                } else {
                    Vec::new()
                });
            }
            Event::Text(text) if is_content(&elements) => {
                content.push_str(&text.unescape().ok()?);
            }
            Event::CData(text) if is_content(&elements) => {
                content.push_str(&text.decode().ok()?);
            }
            Event::End(_) => {
                elements.pop()?;
            }
            Event::Eof => break,
            _ => {}
        }
    }

    let content = content.trim();
    if elements.is_empty() && !content.is_empty() {
        Some(content.to_owned())
    } else {
        None
    }
}

fn is_content(elements: &[Vec<u8>]) -> bool {
    elements.len() == 3
        && elements[0] == b"application"
        && elements[1] == b"initialWindow"
        && elements[2] == b"content"
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use tempfile::TempDir;

    fn descriptor(content: &str) -> String {
        format!(
            "\u{feff}<?xml version=\"1.0\"?><application xmlns=\"http://ns.adobe.com/air/application/17.0\"><initialWindow><content>{content}</content></initialWindow></application>"
        )
    }

    fn write(root: &Path, name: &str, data: impl AsRef<[u8]>) {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    #[test]
    fn detects_packaged_entry_but_not_other_swfs() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "launch.swf", []);
        write(dir.path(), "assets/child.swf", []);
        write(
            dir.path(),
            "META-INF/AIR/application.xml",
            descriptor("launch.swf"),
        );
        assert_eq!(
            detect_runtime(&dir.path().join("launch.swf")),
            PlayerRuntime::AIR
        );
        assert_eq!(
            detect_runtime(&dir.path().join("assets/child.swf")),
            PlayerRuntime::FlashPlayer
        );
    }

    #[test]
    fn matches_nested_url_encoded_entry() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "sub/入口 & game.swf", []);
        write(
            dir.path(),
            "META-INF/AIR/application.xml",
            descriptor("sub/入口%20&amp;%20game.swf?test=1#start"),
        );
        assert_eq!(
            detect_runtime(&dir.path().join("sub/入口 & game.swf")),
            PlayerRuntime::AIR
        );
    }

    #[test]
    fn detects_unpacked_adl_descriptor() {
        for name in ["launch-app.xml", "application.xml"] {
            let dir = TempDir::new().unwrap();
            write(dir.path(), "launch.swf", []);
            write(dir.path(), name, descriptor("launch.swf"));
            assert_eq!(
                detect_runtime(&dir.path().join("launch.swf")),
                PlayerRuntime::AIR
            );
        }
    }

    #[test]
    fn rejects_unrelated_invalid_and_wrong_entry_descriptors() {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "launch.swf", []);
        let swf = dir.path().join("launch.swf");
        assert_eq!(detect_runtime(&swf), PlayerRuntime::FlashPlayer);
        for xml in [
            "<application><initialWindow><content>launch.swf</content></initialWindow></application>".to_owned(),
            descriptor("missing.swf"),
            descriptor("launch.swf").replace("</application>", ""),
            descriptor("launch.swf").replace("/17.0", "/invalid"),
        ] {
            write(dir.path(), "META-INF/AIR/application.xml", xml);
            assert_eq!(detect_runtime(&swf), PlayerRuntime::FlashPlayer);
        }
    }

    #[test]
    fn reads_prefixed_namespace_and_cdata() {
        assert_eq!(
            air_entry_point("<a:application xmlns:a=\"http://ns.adobe.com/air/application/2.0\"><a:initialWindow><a:content><![CDATA[launch.swf]]></a:content></a:initialWindow></a:application>"),
            Some("launch.swf".to_owned())
        );
    }

    #[test]
    fn empty_game_input_preserves_flag_and_positional_syntax() {
        for (args, enabled) in [
            (vec!["player", "launch.swf"], true),
            (vec!["player", "launch.swf", "--empty-game-input"], true),
            (vec!["player", "--empty-game-input", "launch.swf"], true),
            (
                vec!["player", "launch.swf", "--empty-game-input=true"],
                true,
            ),
            (
                vec!["player", "--empty-game-input=false", "launch.swf"],
                false,
            ),
        ] {
            let opt = crate::Opt::try_parse_from(args).unwrap();
            assert_eq!(opt.swf, Path::new("launch.swf"));
            assert_eq!(opt.empty_game_input, enabled);
        }
    }

    #[test]
    fn runtime_override_is_optional_and_accepts_both_modes() {
        assert_eq!(
            crate::Opt::try_parse_from(["player", "launch.swf"])
                .unwrap()
                .runtime,
            None
        );
        for (value, runtime) in [
            ("air", PlayerRuntime::AIR),
            ("flash_player", PlayerRuntime::FlashPlayer),
        ] {
            let opt =
                crate::Opt::try_parse_from(["player", "launch.swf", "--runtime", value]).unwrap();
            assert_eq!(opt.runtime, Some(runtime));
            assert_eq!(
                opt.runtime
                    .unwrap_or_else(|| detect_runtime(Path::new("missing.swf"))),
                runtime
            );
        }
    }
}
