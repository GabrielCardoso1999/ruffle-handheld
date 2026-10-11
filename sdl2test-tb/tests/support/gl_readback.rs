//! Real GLES regression tests. Run explicitly with an EGL surfaceless driver:
//! cargo test -p sdl2test-tb readback_tests -- --ignored --test-threads=1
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
            let platform = get(c"eglGetPlatformDisplayEXT".as_ptr());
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
fn draw(backend: &mut GlRenderBackend, target: BitmapHandle, color: Color) -> Box<dyn SyncHandle> {
    let mut commands = CommandList::new();
    commands.draw_rect(
        color,
        Matrix {
            a: 4.0,
            d: 4.0,
            ..Default::default()
        },
    );
    backend
        .render_offscreen(
            target,
            commands,
            StageQuality::High,
            PixelRegion::for_whole_size(4, 4),
        )
        .unwrap()
}
fn resolve(backend: &mut GlRenderBackend, handle: Box<dyn SyncHandle>) -> Vec<u8> {
    let mut result = Vec::new();
    backend
        .resolve_sync_handle(
            handle,
            Box::new(|data, stride| {
                assert_eq!(stride, 16);
                result.extend_from_slice(data);
            }),
        )
        .unwrap();
    assert_eq!(result.len(), 64);
    assert_eq!(unsafe { backend.gl.get_error() }, glow::NO_ERROR);
    result
}
const RED: Color = Color {
    r: 255,
    g: 0,
    b: 0,
    a: 255,
};
const GREEN: Color = Color {
    r: 0,
    g: 255,
    b: 0,
    a: 255,
};

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn deferred_cancelled_and_live_snapshots_are_correct() {
    for quality in [StageQuality::High, StageQuality::Low] {
        let mut fixture = Fixture::new(quality);
        let b = &mut fixture.backend;
        let target = bitmap(b, [0, 0, 0, 0]);
        let unused = draw(b, target.clone(), RED);
        assert!(b.pending_readbacks.is_empty());
        assert!(b.reusable_readback_pbos.is_empty());
        drop(unused);
        let old = draw(b, target.clone(), RED);
        assert_eq!(b.readbacks_cancelled, 1);
        assert!(b.pending_readbacks.is_empty());
        let latest = draw(b, target.clone(), GREEN);
        assert_eq!(b.readbacks_preserved, 1);
        assert_eq!(b.pending_readbacks.len(), 1);
        assert_eq!(resolve(b, old), [255, 0, 0, 255].repeat(16));
        assert_eq!(resolve(b, latest), [0, 255, 0, 255].repeat(16));
        b.collect_orphaned_readbacks();
        assert!(b.deferred_readbacks.is_empty());
        assert!(b.pending_readbacks.is_empty());
    }
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn cpu_upload_preserves_old_snapshot_and_partial_filter_returns_full_bitmap() {
    let mut fixture = Fixture::new(StageQuality::High);
    let b = &mut fixture.backend;
    let target = bitmap(b, [0, 0, 0, 0]);
    let old = draw(b, target.clone(), RED);
    b.update_texture(
        &target,
        Bitmap::new(4, 4, BitmapFormat::Rgba, [0, 255, 0, 255].repeat(16)),
        PixelRegion::for_whole_size(4, 4),
    )
    .unwrap();
    assert_eq!(resolve(b, old), [255, 0, 0, 255].repeat(16));
    let source = bitmap(b, [0, 0, 255, 255]);
    let filtered = b
        .apply_filter(
            source,
            (0, 0),
            (1, 1),
            target,
            (2, 2),
            Filter::ColorMatrixFilter(swf::ColorMatrixFilter::default()),
        )
        .unwrap();
    let result = resolve(b, filtered);
    for y in 0..4 {
        for x in 0..4 {
            assert_eq!(
                &result[(y * 4 + x) * 4..(y * 4 + x + 1) * 4],
                if x == 2 && y == 2 {
                    &[0, 0, 255, 255]
                } else {
                    &[0, 255, 0, 255]
                }
            );
        }
    }
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn upload_capacity_shrinks_and_idle_cache_budget_preserves_live_texture() {
    let mut fixture = Fixture::new(StageQuality::High);
    let b = &mut fixture.backend;
    let target = bitmap(b, [10, 20, 30, 255]);
    let pbo = b.acquire_upload_pbo().unwrap();
    unsafe {
        b.gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(pbo.buffer));
        b.gl.buffer_data_size(
            glow::PIXEL_UNPACK_BUFFER,
            4 * 1024 * 1024,
            glow::STREAM_DRAW,
        );
        b.gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
    }
    b.upload_pbos.push(UploadPbo {
        size_bytes: 4 * 1024 * 1024,
        ..pbo
    });
    b.upload_bitmap_pbo(
        &Bitmap::new(4, 4, BitmapFormat::Rgba, [10, 20, 30, 255].repeat(16)),
        4,
        4,
        PixelRegion::for_whole_size(4, 4),
        false,
    )
    .unwrap();
    assert_eq!(b.upload_pbos[0].size_bytes, 64);
    for _ in 0..4 {
        let texture = b.create_filter_texture(2048, 2048).unwrap();
        b.scratch_texture_pool.push(ScratchTexture {
            texture,
            width: 2048,
            height: 2048,
        });
    }
    b.trim_gpu_caches();
    assert!(b.idle_gpu_cache_bytes() <= MAX_IDLE_GPU_CACHE_BYTES);
    assert!(b.cache_bytes_evicted >= 16 * 1024 * 1024);
    assert_eq!(
        b.read_texture_pixels(&target, PixelRegion::for_whole_size(4, 4)),
        [10, 20, 30, 255].repeat(16)
    );
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn pending_limit_fallback_and_storage_resize_preserve_old_pixels() {
    let mut fixture = Fixture::new(StageQuality::High);
    let b = &mut fixture.backend;
    let target = bitmap(b, [0, 0, 0, 0]);
    let mut old = Vec::new();
    for _ in 0..MAX_PENDING_READBACKS + 2 {
        old.push(draw(b, target.clone(), RED));
    }
    assert_eq!(b.pending_readbacks.len(), MAX_PENDING_READBACKS);
    b.update_texture(
        &target,
        Bitmap::new(8, 8, BitmapFormat::Rgba, [0, 255, 0, 255].repeat(64)),
        PixelRegion::for_whole_size(8, 8),
    )
    .unwrap();
    for handle in old {
        assert_eq!(resolve(b, handle), [255, 0, 0, 255].repeat(16));
    }
    assert!(b.pending_readbacks.is_empty());
    assert_eq!(
        b.read_texture_pixels(&target, PixelRegion::for_whole_size(8, 8)),
        [0, 255, 0, 255].repeat(64)
    );
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn eager_diagnostic_path_and_stencil_target_preserve_pixel_semantics() {
    let mut fixture = Fixture::new(StageQuality::High);
    let b = &mut fixture.backend;
    let target = bitmap(b, [0, 0, 0, 0]);
    b.eager_readback = true;
    let eager = draw(b, target.clone(), RED);
    assert_eq!(b.pending_readbacks.len(), 1);
    assert!(b.deferred_readbacks.is_empty());
    assert_eq!(resolve(b, eager), [255, 0, 0, 255].repeat(16));
    b.eager_readback = false;
    let old = draw(b, target.clone(), RED);
    let mut commands = CommandList::new();
    commands.push_mask();
    commands.draw_rect(
        Color {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        },
        Matrix {
            a: 4.0,
            d: 4.0,
            ..Default::default()
        },
    );
    commands.activate_mask();
    commands.draw_rect(
        GREEN,
        Matrix {
            a: 4.0,
            d: 4.0,
            ..Default::default()
        },
    );
    commands.deactivate_mask();
    commands.draw_rect(
        Color {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        },
        Matrix {
            a: 4.0,
            d: 4.0,
            ..Default::default()
        },
    );
    commands.pop_mask();
    let masked = b
        .render_offscreen(
            target,
            commands,
            StageQuality::High,
            PixelRegion::for_whole_size(4, 4),
        )
        .unwrap();
    assert_eq!(resolve(b, old), [255, 0, 0, 255].repeat(16));
    assert_eq!(resolve(b, masked), [0, 255, 0, 255].repeat(16));
}
