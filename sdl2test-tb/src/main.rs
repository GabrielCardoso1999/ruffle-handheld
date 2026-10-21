/// SDL2 + OpenGL ES (Glow) Ruffle player
extern crate sdl2;

use clap::Parser;

use std::rc::Rc;
use std::{
    sync::{mpsc, Arc, Mutex, mpsc::Sender},
    time::Instant,
	time::Duration,
    thread::sleep,
    os::raw,
    ffi,
};

use core::{ptr};
use sdl2::event::{Event, WindowEvent};
use sdl2::keyboard::Keycode;
use sdl2::mouse::{MouseButton};
use sdl2::controller::{Button, Axis};
use sdl2::video::GLProfile;

use ruffle_render::backend::RenderBackend;
mod navigator;
mod runtime;
mod keycodes;
mod trace;
mod custom_event;
mod gl_backend;
mod memory;
mod ui_backend;
use custom_event::RuffleEvent;
use gl_backend::GlRenderBackend;

use url::Url;
use ruffle_common::duration::FloatDuration;
use ruffle_core::{
    backend::navigator::OwnedFuture,
    events::{MouseButton as RMouseBtn, PlayerEvent, LogicalKey},
    tag_utils::SwfMovie,
    Player, PlayerBuilder, PlayerRuntime, ViewportDimensions,
};

use ruffle_frontend_utils::{
    backends::navigator::{ExternalNavigatorBackend, FutureSpawner},
    content::ContentDescriptor,
};
use ruffle_frontend_utils::backends::storage::DiskStorageBackend;
use ruffle_frontend_utils::content::PlayingContent;
use ruffle_frontend_utils::backends::audio::CpalAudioBackend;
use ruffle_video_external::backend::ExternalVideoBackend;

use crate::navigator::LinuxNavigatorInterface;
use crate::trace::FileLogBackend;
use crate::ui_backend::SdlUiBackend;
use ruffle_core::backend::audio::NullAudioBackend;
use ruffle_core::font::DefaultFont;

extern "C" {
    fn make_current_tb();
    fn display_output_tb();
}

type GetGlFun =
    unsafe extern "system" fn(func_name: *const raw::c_char) -> *const raw::c_void;

#[derive(Copy, Clone, Eq, PartialEq)]
struct PlayerId(i64);

impl PlayerId {
    fn new() -> Self {
        use std::sync::atomic::{AtomicI64, Ordering};

        static NEXT: AtomicI64 = AtomicI64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(id >= 0, "PlayerId overflowed!");
        Self(id)
    }
}

/// A `Player`-bound future that is currently running.
pub struct PlayerRunnable(async_task::Runnable<PlayerId>);

struct ActivePlayer {
    id: PlayerId,
    player: Arc<Mutex<Player>>,
}

#[derive(Clone)]
pub struct EventSender {
    sender: Sender<RuffleEvent>,
}

impl EventSender {
    pub fn send(&self, event: RuffleEvent) {
        if self.sender.send(event).is_ok() {
	    	//log::info!("sender");
        }
    }
}

/// A bare-bones executor that schedules tasks on the winit event loop.
struct AndroidExecutor {
    event_loop: EventSender,
    player_id: PlayerId,
}

impl<E: std::error::Error + 'static> FutureSpawner<E> for AndroidExecutor {
    fn spawn(&self, future: OwnedFuture<(), E>) {
        // Discard any errors.
        let future = async {
            if let Err(e) = future.await {
                log::error!("Async error: {}", e);
            }
        };

        let event_loop = self.event_loop.clone();
        let scheduler = move |task| {
            let event = RuffleEvent::TaskPoll(PlayerRunnable(task));
            event_loop.send(event)
        };

        let (runnable, task) = async_task::Builder::new()
            .metadata(self.player_id)
            .spawn_local(|_| future, scheduler);

        // The future should run in the background.
        task.detach();
        // Immediately schedule the future to be polled for the first time.
        runnable.schedule();
    }
}



use std::fs::File;  
use std::io::{Read, Error};  
use std::path::Path;  
use std::path::PathBuf;
use ruffle_render::quality::StageQuality;
  
fn read_file_to_vec<P: AsRef<Path>>(path: P) -> Result<Vec<u8>, Error> {  
    let mut file = File::open(path)?;  
    let mut contents = Vec::new();  
    file.read_to_end(&mut contents)?;  
    Ok(contents)  
}

unsafe fn find_library(paths: &[&str]) -> Option<libloading::Library> {
    for path in paths {
        match unsafe { libloading::Library::new(path) } {
            Ok(lib) => return Some(lib),
            _ => continue,
        };
    }
    None
}

#[derive(Parser, Debug)]
#[clap(name = "Offscreen", author, version)]
struct Opt {
    // The swf file
    #[clap(name = "swf")]
    swf: PathBuf,

    #[clap(short = 'W', long = "width", default_value = "640")]
    width: u32,

    #[clap(short = 'H', long = "height", default_value = "480")]
    height: u32,

    #[clap(short = 'Q', long = "quality", default_value = "default")]
    quality: String,

    #[clap(long = "no-audio", action)]
    no_audio: bool,

    /// Override script timeout in seconds (otherwise use SWF ScriptLimits, then 15).
    #[clap(long = "script-timeout", value_parser = clap::value_parser!(u64).range(1..))]
    script_timeout: Option<u64>,

    /// Override automatic AIR descriptor detection: flash_player or air.
    #[clap(long, value_parser = parse_player_runtime)]
    runtime: Option<PlayerRuntime>,

    /// Expose an empty GameInput device list; use =false to disable compatibility mode.
    #[clap(long, action = clap::ArgAction::Set, default_value_t = true,
        num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    empty_game_input: bool,
}

fn parse_player_runtime(value: &str) -> Result<PlayerRuntime, String> {
    value.parse().map_err(|_| "Expected flash_player or air".to_string())
}

//const TARGET_FPS: u64 = 60; // 目标帧率  
const FRAME_TIME: Duration = Duration::from_nanos(16_666_667);
const TRIGGER_PRESS_THRESHOLD:i16 = 0x7000;  // 按下阈值
const TRIGGER_RELEASE_THRESHOLD:i16 = 0x5000;  // 释放阈值（必须 <= PRESS）

#[tokio::main]
async fn main() -> Result<(), String> {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info"),
    )
    .init();

    // Ruffle's core reports script and rendering errors through tracing.
    // Set its subscriber separately so env_logger continues to own log events.
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|error| format!("Unable to initialize core logging: {error}"))?;

    let opt: Opt = Opt::parse();
    let swf_path = opt.swf.canonicalize().unwrap_or_else(|_| opt.swf.clone());
    let path = swf_path.to_str().unwrap();
    let runtime = opt
        .runtime
        .unwrap_or_else(|| runtime::detect_runtime(&swf_path));
    println!(
        "Runtime: {runtime} ({})",
        if opt.runtime.is_some() { "command line" } else { "auto" }
    );

    let swf_name = opt
        .swf
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown");
    let keymap_path = format!("keymap/{}.cfg", swf_name);
    let keymap = keycodes::KeyMap::load(&keymap_path).unwrap_or_else(|| {
        log::error!("No custom keymap found at {}, using defaults", keymap_path);
        keycodes::KeyMap::empty()
    });

	let mut last_frame_time = Instant::now();
    let profile_frames = std::env::var_os("TRIMUI_PROFILE_FRAME").is_some();
    let profile_scene = std::env::var_os("TRIMUI_PROFILE_SCENE").is_some();
    let mut memory_maintenance = memory::MemoryMaintenance::new(profile_frames);
    let mut frame_profile = [0.0_f64; 3];
    let mut profiled_frames = 0_u64;
    let mut last_profiled_loop_frame = 0_u64;
    let mut profiled_loops = 0_u64;
    let mut loop_max_ms = 0.0_f64;
    let mut slow_loops = 0_u64;
    let mut profiled_movie_count = 0_usize;

    let sdl_context = sdl2::init()?;
    
    let game_controller_subsystem = sdl_context.game_controller().unwrap();

    let (width,height)=(opt.width as u32, opt.height as u32);
    let quality : StageQuality = match opt.quality.as_str() {
        "low" => StageQuality::Low,
        "medium" => StageQuality::Medium,
        _ => StageQuality::default()
    };

    unsafe {make_current_tb();}
    //let egl = unsafe { khronos_egl::DynamicInstance::<khronos_egl::EGL1_4>::load_required().expect("load EGL1.4 err") };
    
    let mut gl = unsafe {
        glow::Context::from_loader_function(|name| {
            // 将 &str 转换为 CString
            let c_string = ffi::CString::new(name).unwrap();
            // 获取原始指针 *const c_char
            let c_char_ptr = c_string.as_ptr();
            //log::info!("gl function: {:?}", c_char_ptr);
            let library = find_library(&["libgetGlFunc.so"]).unwrap();
            let get_gl_func: libloading::Symbol<GetGlFun> = library.get(b"getGLFunc").unwrap();
            get_gl_func(c_char_ptr)
        })
    };

    let (sender, receiver) = mpsc::channel::<RuffleEvent>();
    let mut playerbox: Option<ActivePlayer> = None;
    let sender = EventSender {
        sender,
    };

	let viewport_scale_factor: f64 = 1.0;
	let dimensions = ViewportDimensions {
				width: width as u32,
		        height: height as u32,
		        scale_factor: viewport_scale_factor,
		    };

	if playerbox.is_none() {

        let renderer = unsafe {
            GlRenderBackend::new(gl, width, height, quality).unwrap()
        };

		log::info!("render {}",renderer.debug_info().to_string());
        let movie_url = Url::from_file_path(&swf_path).unwrap();
		let player_id = PlayerId::new();

        let future_spawner = AndroidExecutor {
            event_loop: sender.clone(),
            player_id,
        };

		let navigator = ExternalNavigatorBackend::new(
		    movie_url.clone(),
		    None,
		    None,
		    future_spawner,
		    None,
		    true,
		    Default::default(),
		    ruffle_core::backend::navigator::SocketMode::Allow,
		    Rc::new(PlayingContent::DirectFile(ContentDescriptor::new_remote(movie_url))),
		    LinuxNavigatorInterface,
		);

        let ui_backend = SdlUiBackend::new(opt.empty_game_input);
        let cjk_font_names = ui_backend.cjk_font_names();
		let mut builder = PlayerBuilder::new().with_ui(ui_backend)
            .with_player_runtime(runtime);
        if let Some(seconds) = opt.script_timeout {
            builder = builder.with_max_execution_duration(Duration::from_secs(seconds));
        }

		if opt.no_audio {
		    log::warn!("Audio disabled by --no-audio; using NullAudioBackend");
		    builder = builder.with_audio(NullAudioBackend::new());
		} else {
		    match CpalAudioBackend::new(Some("default")) {
		        Ok(audio) => {
					builder = builder.with_audio(audio);
		        }
		        Err(e) => {
		            log::error!("Unable to create audio device: {}", e);
		            log::warn!("Falling back to NullAudioBackend");
		            builder = builder.with_audio(NullAudioBackend::new());
		        }
		    };
		}

		playerbox = Some(ActivePlayer {
            id: player_id,
		    player: builder
		            .with_renderer(renderer)
		            .with_storage(Box::new(DiskStorageBackend::new(PathBuf::from("./"))))
		            .with_navigator(navigator)
		            .with_log(FileLogBackend::new(Some(Path::new("flashlog.txt"))))
		            .with_video(
		                ruffle_video_software::backend::SoftwareVideoBackend::new(),
						//ExternalVideoBackend::new(),
		            )
		            .build(),
		    }
		);

		let player = &playerbox.as_ref().unwrap().player;
		let mut player_lock = player.lock().unwrap();

        let url = Url::from_file_path(&swf_path).unwrap().to_string();

		match read_file_to_vec(&path) {  
			Ok(bytes) => {  
			    // 你可以在这里处理文件内容  
			    let movie = SwfMovie::from_data(&bytes, url, None).unwrap();
			    log::info!(
				    "Loaded SWF version {}, resolution {}x{}",
				    movie.version(),
				    movie.width(),
				    movie.height(),
				);
				player_lock.mutate_with_update_context(|context| {
					context.set_root_movie(movie);
					log::info!(
						"@ {} FPS",
						context.frame_rate,
					);
		        });  
			}  
			Err(e) => {  
			    log::info!("Error reading file: {}", e);
			    player_lock.fetch_root_movie(url.to_string(), Vec::new(), Box::new(|_| {}))  
			}  
		} 

		
		player_lock.set_is_playing(true); // Desktop player will auto-play.

		player_lock.set_letterbox(ruffle_core::config::Letterbox::On);

		player_lock.set_viewport_dimensions(dimensions);

		last_frame_time = Instant::now();

		log::info!("MOVIE STARTED");
	}

    // 尝试打开第一个控制器
    let mut controller = None;
    let mut event_pump = sdl_context.event_pump()?;
    let mut use_mouse = true;
    let mut backbtn_pressed = false;
    let mut dpad2wasd = false;
    let mut mouse_x =100.0;
    let mut mouse_y =100.0;
    let mut v_mouse = keycodes::VirtualMouse::new((width/2) as f32, (height/2) as f32);
    let mut left_trigger_active = false;
    let mut right_trigger_active =false;
    //let cr = cursor_renderer.unwrap();
    
    'running: loop {
        let loop_started = profile_frames.then(Instant::now);
		let mut needs_redraw = false;

        //if let Some(event) = event_pump.poll_event() {
        for event in event_pump.poll_iter() {
            match event {
                // 控制器设备连接
                Event::ControllerDeviceAdded { which, .. } => {
                    println!("控制器已连接: {}", which);
                    if controller.is_none() {
                        controller = Some(game_controller_subsystem.open(which).unwrap());
                    }
                }

                // 控制器设备移除
                Event::ControllerDeviceRemoved { which, .. } => {
                    println!("控制器已移除: {}", which);
                    if let Some(ref c) = controller {
                        if c.instance_id() == which {
                            controller = None;
                        }
                    }
                }
                Event::Window {
                    window_id: _,
                    win_event: WindowEvent::Close,
                    ..
                } => {
                    println!("close");
                    break 'running;
                }

                // 控制器按钮按下
                Event::ControllerButtonDown { button, .. } => {
                    v_mouse.handle_button_down(button);
                    println!("按钮按下: {:?}", button);

                    if button == Button::Back {
                        backbtn_pressed = true;
                    }

                    if use_mouse && button == Button::Y {
                        let ruffle_event = PlayerEvent::MouseDown {
                            //按下鼠标左键
                            x: mouse_x as f64,
                            y: mouse_y as f64,
                            button: RMouseBtn::Left, // TODO
                            index: None,             // TODO
                        };
                        if let Some(player) = playerbox.as_ref() {
                            player.player.lock().unwrap().handle_event(ruffle_event);
                        };
                        println!("按下鼠标 mouse_x: {}, mouse_y:{}", mouse_x, mouse_y);
                    }

                    if !use_mouse {
                        if let Some(player) = playerbox.as_ref() {
                            let kc = keymap.button_to_keycode(button, dpad2wasd);
                            match keycodes::sdl2_keycode_to_ruffle_key_descriptor(kc) {
                                Some(key_descriptor) => {
                                    let ruffle_event = PlayerEvent::KeyDown {
                                        key: key_descriptor,
                                    };
                                    player.player.lock().unwrap().handle_event(ruffle_event);
                                    if let LogicalKey::Character(c) = key_descriptor.logical_key {
                                        let event = PlayerEvent::TextInput { codepoint: c };
                                        log::info!("faking text input: {:?}", c);
                                        player.player.lock().unwrap().handle_event(event);
                                    }

                                    needs_redraw = true;
                                }
                                None => {
                                    println!("Failed to convert SDL2 keycode {} to Ruffle keycode and character.", kc);
                                }
                            }
                        }
                    }

                    match button {
                        Button::Guide => {
                            println!("Guide 键按下退出");
                            break 'running;
                        }
                        Button::X => {
                            if backbtn_pressed {
                                use_mouse = !use_mouse;
                                backbtn_pressed = false;
                            }
                        }
                        Button::Start => {
                            if backbtn_pressed {
                                dpad2wasd = !dpad2wasd;
                                backbtn_pressed = false;
                            }
                        }
                        _ => {}
                    }
                }

                // 控制器按钮释放
                Event::ControllerButtonUp { button, .. } => {
                    v_mouse.handle_button_up(button);
                    println!("按钮释放: {:?}", button);

                    if button == Button::Back {
                        backbtn_pressed = false;
                    }

                    if use_mouse && button == Button::Y {
                        let ruffle_event = PlayerEvent::MouseUp {
                            x: mouse_x as f64,
                            y: mouse_y as f64,
                            button: RMouseBtn::Left, // TODO
                        };
                        if let Some(player) = playerbox.as_ref() {
                            player.player.lock().unwrap().handle_event(ruffle_event);
                        };
                        println!("释放鼠标 mouse_x: {}, mouse_y:{}", mouse_x, mouse_y);
                    }
                    if !use_mouse {
                        if let Some(player) = playerbox.as_ref() {
                            let kc = keymap.button_to_keycode(button, dpad2wasd);
                            match keycodes::sdl2_keycode_to_ruffle_key_descriptor(kc) {
                                Some(key_descriptor) => {
                                    let ruffle_event = PlayerEvent::KeyUp {
                                        key: key_descriptor,
                                    };
                                    player.player.lock().unwrap().handle_event(ruffle_event);
                                }
                                None => {
                                    println!("Failed to convert SDL2 keycode {} to Ruffle keycode and character.", kc);
                                }
                            }
                        }
                    }
                }

                // 控制器轴移动（摇杆）
                Event::ControllerAxisMotion { axis, value, .. } => {
                    //println!("轴移动: {:?} = {}", axis, value);
                    //v_mouse.handle_axis(axis, value);

                    match axis {
                        Axis::TriggerLeft => {
                            if !left_trigger_active && value > TRIGGER_PRESS_THRESHOLD {
                                left_trigger_active = true;
                                //按下扳机
                                if let Some(player) = playerbox.as_ref() {
                                    let kc = keymap.button_to_keycode(Button::Paddle1, dpad2wasd);
                                    match keycodes::sdl2_keycode_to_ruffle_key_descriptor(kc) {
                                        Some(key_descriptor) => {
                                            let ruffle_event = PlayerEvent::KeyDown {
                                                key: key_descriptor,
                                            };
                                            player.player.lock().unwrap().handle_event(ruffle_event);
                                            if let LogicalKey::Character(c) = key_descriptor.logical_key {
                                                let event = PlayerEvent::TextInput { codepoint: c };
                                                log::info!("faking text input: {:?}", c);
                                                player.player.lock().unwrap().handle_event(event);
                                            }

                                            needs_redraw = true;
                                        }
                                        None => {
                                            println!("Failed to convert SDL2 keycode {} to Ruffle keycode and character.", kc);
                                        }
                                    }
                                }
                            }
                            else if left_trigger_active && value < TRIGGER_RELEASE_THRESHOLD {
                                left_trigger_active = false;
                                // 释放扳机
                                if let Some(player) = playerbox.as_ref() {
                                    let kc = keymap.button_to_keycode(Button::Paddle1, dpad2wasd);
                                    match keycodes::sdl2_keycode_to_ruffle_key_descriptor(kc) {
                                        Some(key_descriptor) => {
                                            let ruffle_event = PlayerEvent::KeyUp {
                                                key: key_descriptor,
                                            };
                                            player.player.lock().unwrap().handle_event(ruffle_event);
                                        }
                                        None => {
                                            println!("Failed to convert SDL2 keycode {} to Ruffle keycode and character.", kc);
                                        }
                                    }
                                }
                            }
                        },
                        Axis::TriggerRight => {
                            if !right_trigger_active && value > TRIGGER_PRESS_THRESHOLD {
                                right_trigger_active = true;
                                //按下扳机
                                if let Some(player) = playerbox.as_ref() {
                                    let kc = keymap.button_to_keycode(Button::Paddle2, dpad2wasd);
                                    match keycodes::sdl2_keycode_to_ruffle_key_descriptor(kc) {
                                        Some(key_descriptor) => {
                                            let ruffle_event = PlayerEvent::KeyDown {
                                                key: key_descriptor,
                                            };
                                            player.player.lock().unwrap().handle_event(ruffle_event);
                                            if let LogicalKey::Character(c) = key_descriptor.logical_key {
                                                let event = PlayerEvent::TextInput { codepoint: c };
                                                log::info!("faking text input: {:?}", c);
                                                player.player.lock().unwrap().handle_event(event);
                                            }

                                            needs_redraw = true;
                                        }
                                        None => {
                                            println!("Failed to convert SDL2 keycode {} to Ruffle keycode and character.", kc);
                                        }
                                    }
                                }
                            }
                            else if right_trigger_active && value < TRIGGER_RELEASE_THRESHOLD {
                                right_trigger_active = false;
                                // 释放扳机
                                if let Some(player) = playerbox.as_ref() {
                                    let kc = keymap.button_to_keycode(Button::Paddle2, dpad2wasd);
                                    match keycodes::sdl2_keycode_to_ruffle_key_descriptor(kc) {
                                        Some(key_descriptor) => {
                                            let ruffle_event = PlayerEvent::KeyUp {
                                                key: key_descriptor,
                                            };
                                            player.player.lock().unwrap().handle_event(ruffle_event);
                                        }
                                        None => {
                                            println!("Failed to convert SDL2 keycode {} to Ruffle keycode and character.", kc);
                                        }
                                    }
                                }
                            }
                        },
                        _ => {}
                    }

                }

                Event::Quit { .. } => {
                    println!("quit");
                    break 'running;
                }
                _ => {}
            }
        }

        if use_mouse {
            let previous_mouse_position = (mouse_x, mouse_y);
            (mouse_x, mouse_y) = v_mouse.update(width as f32, height as f32);
            needs_redraw |= (mouse_x, mouse_y) != previous_mouse_position;
            let ruffle_event = PlayerEvent::MouseMove { x: mouse_x as f64, y: mouse_y as f64 };
            if let Some(player) = playerbox.as_ref() {
                player.player.lock().unwrap().handle_event(ruffle_event);
            }
            else {
                // 再次启用虚拟鼠标时不累加停用期间的时间，避免首帧跳变。
                v_mouse.reset_timing();
            }
        }
        
        //处理往sender里发的事件
        match receiver.try_recv()
        {
            Err(_) => {}
            Ok(RuffleEvent::TaskPoll(task)) => {
                if let Some(player) = playerbox.as_ref() {
                    if *task.0.metadata() == player.id {
                        task.0.run();
                    }
                }
            }
            Ok(RuffleEvent::VirtualKeyEvent {
                down,
                key_descriptor,
            }) => {
                if let Some(player) = playerbox.as_ref() {
                    let ruffle_event = match down {
                        true => {
                            PlayerEvent::KeyDown {
                                key: key_descriptor,
                            }
                        }
                        false => {
                            PlayerEvent::KeyUp { key: key_descriptor }
                        }
                    };
                    player.player.lock().unwrap().handle_event(ruffle_event);
                    if down {
                        // NOTE: this is a HACK
                        if let LogicalKey::Character(c) = key_descriptor.logical_key {
                            let event = PlayerEvent::TextInput { codepoint: c };
                            log::info!("faking text input: {:?}", c);
                            player.player.lock().unwrap().handle_event(event);
                        }
                    }

                    needs_redraw = true;
                }
            }
            Ok(RuffleEvent::RunContextMenuCallback(index)) => {
                if let Some(player) = playerbox.as_ref() {
                    player
                        .player
                        .lock()
                        .unwrap()
                        .run_context_menu_callback(index);
                }
            }
            Ok(RuffleEvent::ClearContextMenu) => {
                if let Some(player) = playerbox.as_ref() {
                    player.player.lock().unwrap().clear_custom_menu_items();
                }
            }
            Ok(RuffleEvent::RequestContextMenu) => {//java获取rust中player的菜单，rust会回调java的函数，把结果传给java
                if let Some(player) = playerbox.as_ref() {
                    log::info!("preparing context menu!");
                    let _items = player.player.lock().unwrap().prepare_context_menu();

                }
            }
        }

        let tick_time = Instant::now();
        let dt = tick_time.duration_since(last_frame_time).as_micros();
        if dt > 0 {
            last_frame_time = tick_time;
            if let Some(player) = playerbox.as_ref() {
                if let Ok(mut player) = player.player.lock() {
                    //tick对运行帧率进行控制，跟渲染频率是两部分
                    player.tick(FloatDuration::from_millis(dt as f64 / 1000.0));
                    needs_redraw |= player.needs_render();
                }
            }
        }

        if profile_frames {
            frame_profile[0] += tick_time.elapsed().as_secs_f64() * 1000.0;
        }
        if needs_redraw {
            if let Some(player) = playerbox.as_ref() {
                if let Ok(mut player) = player.player.lock() {

                    let render_started = profile_frames.then(Instant::now);
                    if use_mouse
                    {
                        //log::info!("render_mouse mouse_x: {}, mouse_y:{}", mouse_x, mouse_y);
                        player.render_mouse(mouse_x, mouse_y);
                    }
                    else {

                        player.render();
                    }

                    if let Some(started) = render_started {
                        frame_profile[1] += started.elapsed().as_secs_f64() * 1000.0;
                    }
                    let swap_started = profile_frames.then(Instant::now);
                    unsafe {display_output_tb();}
                    if let Some(started) = swap_started {
                        frame_profile[2] += started.elapsed().as_secs_f64() * 1000.0;
                        profiled_frames += 1;
                        if profiled_frames % 60 == 0 {
                            player.mutate_with_update_context(|context| {
                                let metrics = context.gc().metrics();
                                let movies: Vec<_> = context.library.known_movies().collect();
                                let movie_bytes: usize = movies.iter().map(|movie| movie.data().len()).sum();
                                let mut payloads = std::collections::HashSet::new();
                                let unique_movie_bytes: usize = movies.iter().filter(|movie| {
                                    payloads.insert(movie.data().as_ptr())
                                }).map(|movie| movie.data().len()).sum();
                                let characters: usize = movies.iter().filter_map(|movie| {
                                    context.library.library_for_movie(movie.clone())
                                }).map(|library| library.characters().len()).sum();
                                eprintln!("MEMORYPROFILE frames={} gc_MiB={:.3} external_MiB={:.3} movies={} movie_MiB={:.3} characters={} movie_unique_MiB={:.3}",
                                    profiled_frames, metrics.total_gc_allocation() as f64 / 1048576.0,
                                    metrics.total_external_allocation() as f64 / 1048576.0,
                                    movies.len(), movie_bytes as f64 / 1048576.0, characters,
                                    unique_movie_bytes as f64 / 1048576.0);
                                if movies.len() != profiled_movie_count {
                                    profiled_movie_count = movies.len();
                                    let mut urls = std::collections::BTreeMap::new();
                                    for movie in &movies {
                                        *urls.entry(movie.url()).or_insert(0_usize) += 1;
                                    }
                                    for (url, instances) in urls {
                                        eprintln!("MOVIEPROFILE frames={} instances={} url={:?}", profiled_frames, instances, url);
                                    }
                                }
                            });
                            eprintln!("FRAMEPROFILE frames={} tick_ms={:.3} render_ms={:.3} swap_ms={:.3}",
                                profiled_frames, frame_profile[0], frame_profile[1], frame_profile[2]);
                            if profile_scene && profiled_frames % 300 == 0 {
                                eprintln!("SCENEPROFILE frames={}", profiled_frames);
                                player.log_scene_profile();
                            }
                        }
                    }
                }
            }
        }

        memory_maintenance.poll();
        if let Some(started) = loop_started {
            let loop_ms = started.elapsed().as_secs_f64() * 1000.0;
            profiled_loops += 1;
            loop_max_ms = loop_max_ms.max(loop_ms);
            slow_loops += u64::from(loop_ms >= 100.0);
            if profiled_frames != last_profiled_loop_frame && profiled_frames % 60 == 0 {
                eprintln!("LOOPPROFILE frames={} loops={} max_ms={:.3} over_100ms={}",
                    profiled_frames, profiled_loops, loop_max_ms, slow_loops);
                last_profiled_loop_frame = profiled_frames;
                profiled_loops = 0;
                loop_max_ms = 0.0;
                slow_loops = 0;
            }
        }

        // Player 会根据 SWF 帧率、帧累加器和 Flash timer 计算下次唤醒时间。
        // deadline 以 tick_time 为基准，因此 render/swap 的耗时会自动从等待时间中扣除。
        let mut time_until_next_frame = FRAME_TIME;
        if let Some(player) = playerbox.as_ref() {
            if let Ok(player) = player.player.lock() {
                time_until_next_frame = player.time_til_next_frame();
            }
        }
        if use_mouse {
            // 虚拟鼠标需要稳定的输入采样频率，不跟随低帧率 SWF 一起降到 12/24 Hz。
            time_until_next_frame = time_until_next_frame.min(FRAME_TIME);
        }

        let next_frame_deadline = tick_time + time_until_next_frame;
        let wait_duration = next_frame_deadline.saturating_duration_since(Instant::now());
        if !wait_duration.is_zero() {
            sleep(wait_duration);
        }
    }

    Ok(())
}

#[cfg(test)]
mod script_timeout_tests {
    use super::Opt;
    use clap::Parser;

    #[test]
    fn distinguishes_omitted_timeout_from_explicit_default() {
        assert_eq!(
            Opt::try_parse_from(["sdl2test-tb", "game.swf"])
                .unwrap()
                .script_timeout,
            None
        );
        assert_eq!(
            Opt::try_parse_from(["sdl2test-tb", "game.swf", "--script-timeout", "15"])
                .unwrap()
                .script_timeout,
            Some(15)
        );
        assert_eq!(
            Opt::try_parse_from(["sdl2test-tb", "game.swf", "--script-timeout", "120"])
                .unwrap()
                .script_timeout,
            Some(120)
        );
    }

    #[test]
    fn rejects_zero_and_invalid_timeout() {
        for value in ["0", "-1", "invalid"] {
            assert!(
                Opt::try_parse_from(["sdl2test-tb", "game.swf", "--script-timeout", value])
                    .is_err()
            );
        }
    }
}
