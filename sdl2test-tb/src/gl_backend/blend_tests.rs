//! Pixel regressions for effect blending; requires a surfaceless EGL/GLES3 driver.
use super::*;
use libloading::Library;
use std::ffi::{c_char, c_void, CString};

type Ptr = *mut c_void;
struct Egl {
    lib: &'static Library,
    display: Ptr,
    context: Ptr,
    surface: Ptr,
}
impl Drop for Egl {
    fn drop(&mut self) {
        unsafe {
            let make: libloading::Symbol<unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr) -> u32> =
                self.lib.get(b"eglMakeCurrent").unwrap();
            make(
                self.display,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            let destroy: libloading::Symbol<unsafe extern "C" fn(Ptr, Ptr) -> u32> =
                self.lib.get(b"eglDestroySurface").unwrap();
            destroy(self.display, self.surface);
            let destroy: libloading::Symbol<unsafe extern "C" fn(Ptr, Ptr) -> u32> =
                self.lib.get(b"eglDestroyContext").unwrap();
            destroy(self.display, self.context);
            let terminate: libloading::Symbol<unsafe extern "C" fn(Ptr) -> u32> =
                self.lib.get(b"eglTerminate").unwrap();
            terminate(self.display);
        }
    }
}
// Fields drop in order: GPU resources first, then their current EGL context.
struct Fixture {
    backend: GlRenderBackend,
    _egl: Egl,
}
impl Fixture {
    fn new(quality: StageQuality) -> Self {
        unsafe {
            // Mesa retains thread-local driver callbacks until the test thread exits.
            // Keep the loader alive for the process rather than dlclose it early.
            static EGL_LIBRARY: std::sync::OnceLock<Library> = std::sync::OnceLock::new();
            let lib = EGL_LIBRARY.get_or_init(|| Library::new("libEGL.so.1").unwrap());
            let get: libloading::Symbol<unsafe extern "C" fn(*const c_char) -> *const c_void> =
                lib.get(b"eglGetProcAddress").unwrap();
            let platform = get(b"eglGetPlatformDisplayEXT\0".as_ptr().cast());
            assert!(!platform.is_null());
            let platform: unsafe extern "C" fn(u32, Ptr, *const i32) -> Ptr =
                std::mem::transmute(platform);
            let display = platform(0x31DD, std::ptr::null_mut(), std::ptr::null());
            let init: libloading::Symbol<unsafe extern "C" fn(Ptr, *mut i32, *mut i32) -> u32> =
                lib.get(b"eglInitialize").unwrap();
            assert_ne!(init(display, std::ptr::null_mut(), std::ptr::null_mut()), 0);
            let bind: libloading::Symbol<unsafe extern "C" fn(u32) -> u32> =
                lib.get(b"eglBindAPI").unwrap();
            assert_ne!(bind(0x30A0), 0);
            let choose: libloading::Symbol<
                unsafe extern "C" fn(Ptr, *const i32, *mut Ptr, i32, *mut i32) -> u32,
            > = lib.get(b"eglChooseConfig").unwrap();
            let attrs = [
                0x3033, 1, 0x3040, 0x40, 0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3021, 8, 0x3038,
            ];
            let mut config = std::ptr::null_mut();
            let mut count = 0;
            assert_ne!(
                choose(display, attrs.as_ptr(), &mut config, 1, &mut count),
                0
            );
            assert_eq!(count, 1);
            let create: libloading::Symbol<unsafe extern "C" fn(Ptr, Ptr, Ptr, *const i32) -> Ptr> =
                lib.get(b"eglCreateContext").unwrap();
            let context = create(
                display,
                config,
                std::ptr::null_mut(),
                [0x3098, 3, 0x3038].as_ptr(),
            );
            assert!(!context.is_null());
            let create: libloading::Symbol<unsafe extern "C" fn(Ptr, Ptr, *const i32) -> Ptr> =
                lib.get(b"eglCreatePbufferSurface").unwrap();
            let surface = create(display, config, [0x3057, 16, 0x3056, 16, 0x3038].as_ptr());
            assert!(!surface.is_null());
            let make: libloading::Symbol<unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr) -> u32> =
                lib.get(b"eglMakeCurrent").unwrap();
            assert_ne!(make(display, surface, surface, context), 0);
            let gl = glow::Context::from_loader_function(|name| {
                get(CString::new(name).unwrap().as_ptr())
            });
            let mut backend = GlRenderBackend::new(gl, 16, 16, quality).unwrap();
            backend.eager_readback = false;
            Self {
                backend,
                _egl: Egl {
                    lib,
                    display,
                    context,
                    surface,
                },
            }
        }
    }
}
fn bitmap(backend: &mut GlRenderBackend, color: [u8; 4]) -> BitmapHandle {
    backend
        .register_bitmap(Bitmap::new(4, 4, BitmapFormat::Rgba, color.repeat(16)))
        .unwrap()
}
fn pixels(backend: &mut GlRenderBackend, target: BitmapHandle, commands: CommandList) -> Vec<u8> {
    let sync = backend
        .render_offscreen(
            target,
            commands,
            StageQuality::High,
            PixelRegion::for_whole_size(4, 4),
        )
        .unwrap();
    let mut result = Vec::new();
    backend
        .resolve_sync_handle(
            sync,
            Box::new(|data, stride| {
                assert_eq!(stride, 16);
                result.extend_from_slice(data);
            }),
        )
        .unwrap();
    assert_eq!(unsafe { backend.gl.get_error() }, glow::NO_ERROR);
    result
}

fn effect(backend: &mut GlRenderBackend, color: [u8; 4]) -> CommandList {
    let image = bitmap(backend, color);
    let mut commands = CommandList::new();
    commands.render_bitmap(image, Transform::default(), false, PixelSnapping::Never);
    commands
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn screen_effect_preserves_black_background_and_composites_alpha() {
    let mut fixture = Fixture::new(StageQuality::High);
    let b = &mut fixture.backend;
    // RGBA inputs are already premultiplied, including transparent destinations.
    for (destination, source) in [
        ([64, 128, 192, 255], [0, 0, 0, 255]),
        ([64, 128, 192, 255], [128, 64, 32, 255]),
        ([64, 128, 192, 255], [64, 32, 16, 128]),
        ([32, 64, 96, 128], [64, 32, 16, 128]),
        ([0, 0, 0, 0], [64, 32, 16, 128]),
        ([64, 128, 192, 255], [0, 0, 0, 0]),
    ] {
        let target = bitmap(b, destination);
        let source_commands = effect(b, source);
        let mut commands = CommandList::new();
        commands.blend(source_commands, RenderBlendMode::Builtin(BlendMode::Screen));
        let actual = pixels(b, target, commands);
        let mut expected = [0.0; 4];
        for channel in 0..3 {
            let s = source[channel] as f32;
            let d = destination[channel] as f32;
            expected[channel] = s + d - s * d / 255.0;
        }
        expected[3] = source[3] as f32 + destination[3] as f32 * (1.0 - source[3] as f32 / 255.0);
        assert_eq!(actual.len(), 64);
        for pixel in actual.chunks_exact(4) {
            for channel in 0..4 {
                assert!((pixel[channel] as f32 - expected[channel]).abs() <= 1.5,
                    "destination={destination:?} source={source:?} pixel={pixel:?} expected={expected:?}");
            }
        }
    }
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn screen_blend_restores_normal_after_nested_and_outer_commands() {
    let mut fixture = Fixture::new(StageQuality::High);
    let b = &mut fixture.backend;
    let target = bitmap(b, [40, 80, 120, 255]);
    let black = effect(b, [0, 0, 0, 255]);
    let normal = effect(b, [64, 0, 0, 128]);
    let final_normal = effect(b, [0, 32, 0, 128]);
    let mut screen = CommandList::new();
    screen.blend(normal, RenderBlendMode::Builtin(BlendMode::Normal));
    screen.blend(black, RenderBlendMode::Builtin(BlendMode::Screen));
    let mut commands = CommandList::new();
    commands.blend(screen, RenderBlendMode::Builtin(BlendMode::Screen));
    commands.commands.extend(final_normal.commands);
    let actual = pixels(b, target, commands);
    for pixel in actual.chunks_exact(4) {
        for (channel, expected) in pixel.iter().zip([42, 52, 30, 255]) {
            assert!((*channel as i32 - expected).abs() <= 2, "pixel={pixel:?}");
        }
    }
}
