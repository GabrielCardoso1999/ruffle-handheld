//! Run a self-contained SWF physics fixture without SDL or a display server.
use ruffle_core::{
    PlayerBuilder, backend::log::LogBackend, loader::LoadBehavior, tag_utils::SwfMovie,
};
use std::time::Duration;

struct Trace;
impl LogBackend for Trace {
    fn avm_trace(&self, message: &str) {
        println!("{message}");
    }
    fn avm_warning(&self, message: &str) {
        eprintln!("{message}");
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("expected fixture.swf")?;
    let data = std::fs::read(&path)?;
    let url = url::Url::from_file_path(std::fs::canonicalize(path)?).map_err(|_| "invalid path")?;
    let movie = SwfMovie::from_data(&data, url.to_string(), None)?;
    let player = PlayerBuilder::new()
        .with_movie(movie)
        .with_log(Trace)
        .with_autoplay(true)
        .with_load_behavior(LoadBehavior::Blocking)
        .with_max_execution_duration(Duration::from_secs(120))
        .build();
    let mut player = player.lock().unwrap();
    let frames = std::env::args()
        .nth(2)
        .map(|s| s.parse::<usize>())
        .transpose()?
        .unwrap_or(3);
    for _ in 0..frames {
        player.run_frame();
    }
    Ok(())
}
