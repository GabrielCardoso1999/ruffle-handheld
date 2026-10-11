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

fn reference_lighten(destination: [u8; 4], source: [u8; 4]) -> [f32; 4] {
    let sa = source[3] as f32 / 255.0;
    let da = destination[3] as f32 / 255.0;
    let mut result = [0.0; 4];
    // Reference using straight colors and source-over, independent of the shader.
    for channel in 0..3 {
        let s = if sa == 0.0 {
            0.0
        } else {
            source[channel] as f32 / sa
        };
        let d = if da == 0.0 {
            0.0
        } else {
            destination[channel] as f32 / da
        };
        result[channel] =
            sa * ((1.0 - da) * s + da * s.max(d)) + (1.0 - sa) * destination[channel] as f32;
    }
    result[3] = 255.0 * (sa + da * (1.0 - sa));
    result
}

fn assert_pixel(actual: &[u8], expected: [f32; 4]) {
    for channel in 0..4 {
        assert!(
            (actual[channel] as f32 - expected[channel]).abs() <= 1.5,
            "pixel={actual:?} expected={expected:?}"
        );
    }
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn lighten_handles_black_white_and_transparent_effects() {
    for quality in [StageQuality::High, StageQuality::Low] {
        let mut fixture = Fixture::new(quality);
        let b = &mut fixture.backend;
        for (destination, source) in [
            ([64, 128, 192, 255], [0, 0, 0, 255]),
            ([64, 128, 192, 255], [255, 255, 255, 255]),
            ([64, 128, 192, 255], [128, 128, 128, 128]),
            ([64, 128, 192, 255], [100, 20, 50, 128]),
            ([32, 64, 96, 128], [64, 32, 16, 128]),
            ([0, 0, 0, 0], [64, 32, 16, 128]),
            ([64, 128, 192, 255], [0, 0, 0, 0]),
        ] {
            let target = bitmap(b, destination);
            let image = effect(b, source);
            let mut commands = CommandList::new();
            commands.blend(image, RenderBlendMode::Builtin(BlendMode::Lighten));
            let actual = pixels(b, target, commands);
            for pixel in actual.chunks_exact(4) {
                assert_pixel(pixel, reference_lighten(destination, source));
            }
            assert_eq!(b.scratch_texture_pool.len(), 1);
        }
    }
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn lighten_preserves_masks_and_restores_normal_shader_state() {
    let mut fixture = Fixture::new(StageQuality::High);
    let b = &mut fixture.backend;
    let target = bitmap(b, [40, 80, 120, 255]);
    let mut image = CommandList::new();
    image.draw_rect(
        Color {
            r: 255,
            g: 255,
            b: 255,
            a: 128,
        },
        Matrix {
            a: 4.0,
            d: 4.0,
            ..Default::default()
        },
    );
    let mut commands = CommandList::new();
    let mask = Matrix {
        a: 2.0,
        d: 4.0,
        ..Default::default()
    };
    commands.push_mask();
    commands.draw_rect(Color::WHITE, mask);
    commands.activate_mask();
    commands.blend(image, RenderBlendMode::Builtin(BlendMode::Lighten));
    commands.deactivate_mask();
    commands.draw_rect(Color::WHITE, mask);
    commands.pop_mask();
    // Same color program, after the Lighten scope: black must replace this column.
    commands.draw_rect(
        Color {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        },
        Matrix {
            a: 1.0,
            d: 4.0,
            tx: Twips::from_pixels(3.0),
            ..Default::default()
        },
    );
    let actual = pixels(b, target, commands);
    for (i, pixel) in actual.chunks_exact(4).enumerate() {
        let expected = match i % 4 {
            0 | 1 => reference_lighten([40, 80, 120, 255], [128, 128, 128, 128]),
            2 => [40.0, 80.0, 120.0, 255.0],
            _ => [0.0, 0.0, 0.0, 255.0],
        };
        assert_pixel(pixel, expected);
    }
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn lighten_snapshots_default_framebuffer_with_screen_orientation() {
    let mut fixture = Fixture::new(StageQuality::High);
    let b = &mut fixture.backend;
    let image = bitmap(b, [128, 128, 128, 128]);
    let mut effect = CommandList::new();
    effect.render_bitmap(
        image,
        Transform {
            matrix: Matrix {
                tx: Twips::from_pixels(3.0),
                ty: Twips::from_pixels(5.0),
                ..Default::default()
            },
            ..Default::default()
        },
        false,
        PixelSnapping::Never,
    );
    let mut commands = CommandList::new();
    commands.blend(effect, RenderBlendMode::Builtin(BlendMode::Lighten));
    b.render_to_screen(
        Color {
            r: 40,
            g: 80,
            b: 120,
            a: 255,
        },
        commands,
    )
    .unwrap();
    let mut actual = [0; 4];
    unsafe {
        b.gl.read_pixels(
            4,
            8,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(&mut actual),
        );
    }
    assert_pixel(
        &actual,
        reference_lighten([40, 80, 120, 255], [128, 128, 128, 128]),
    );
    unsafe {
        b.gl.read_pixels(
            4,
            3,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(&mut actual),
        );
    }
    assert_pixel(&actual, [40.0, 80.0, 120.0, 255.0]);
    assert_eq!(unsafe { b.gl.get_error() }, glow::NO_ERROR);
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn destination_blends_handle_transformed_bitmap_color_and_gradient_shapes() {
    use ruffle_render::bitmap::BitmapSize;
    use ruffle_render::shape_utils::{DrawCommand, DrawPath, FillRule};
    struct ImageSource(BitmapHandle);
    impl BitmapSource for ImageSource {
        fn bitmap_size(&self, _: u16) -> Option<BitmapSize> {
            Some(BitmapSize {
                width: 4,
                height: 4,
            })
        }
        fn bitmap_handle(&self, _: u16, _: &mut dyn RenderBackend) -> Option<BitmapHandle> {
            Some(self.0.clone())
        }
    }
    let mut fixture = Fixture::new(StageQuality::High);
    let b = &mut fixture.backend;
    let source = ImageSource(bitmap(b, [128, 128, 128, 128]));
    let white = Color {
        r: 255,
        g: 255,
        b: 255,
        a: 128,
    };
    let styles = [
        swf::FillStyle::Bitmap {
            id: 1,
            matrix: swf::Matrix {
                a: swf::Fixed16::from_f32(20.0),
                d: swf::Fixed16::from_f32(20.0),
                ..Default::default()
            },
            is_smoothed: false,
            is_repeating: false,
        },
        swf::FillStyle::Color(white),
        swf::FillStyle::LinearGradient(swf::Gradient {
            matrix: swf::Matrix::default(),
            spread: GradientSpread::Pad,
            interpolation: GradientInterpolation::Rgb,
            records: vec![
                swf::GradientRecord {
                    ratio: 0,
                    color: white,
                },
                swf::GradientRecord {
                    ratio: 255,
                    color: white,
                },
            ],
        }),
    ];
    for mode in [BlendMode::Lighten, BlendMode::Overlay] {
        for style in &styles {
            let point = |x: f64, y: f64| swf::Point {
                x: Twips::from_pixels(x),
                y: Twips::from_pixels(y),
            };
            let rect = swf::Rectangle {
                x_min: Twips::ZERO,
                y_min: Twips::ZERO,
                x_max: Twips::from_pixels(2.0),
                y_max: Twips::from_pixels(2.0),
            };
            let shape = b.register_shape(
                DistilledShape {
                    paths: vec![DrawPath::Fill {
                        style,
                        commands: vec![
                            DrawCommand::MoveTo(point(0.0, 0.0)),
                            DrawCommand::LineTo(point(2.0, 0.0)),
                            DrawCommand::LineTo(point(2.0, 2.0)),
                            DrawCommand::LineTo(point(0.0, 2.0)),
                            DrawCommand::LineTo(point(0.0, 0.0)),
                        ],
                        winding_rule: FillRule::EvenOdd,
                    }],
                    shape_bounds: rect,
                    edge_bounds: rect,
                    id: 1,
                },
                &source,
            );
            let target = bitmap(b, [40, 80, 120, 255]);
            let mut effect = CommandList::new();
            effect.render_shape(
                shape,
                Transform {
                    matrix: Matrix {
                        a: 0.0,
                        b: 1.0,
                        c: -1.0,
                        d: 0.0,
                        tx: Twips::from_pixels(3.0),
                        ty: Twips::from_pixels(1.0),
                    },
                    ..Default::default()
                },
            );
            let mut commands = CommandList::new();
            commands.blend(effect, RenderBlendMode::Builtin(mode));
            // This switches from the shape shader to bitmap drawing after Lighten.
            commands.commands.extend(effect_bitmap_black(b).commands);
            let actual = pixels(b, target, commands);
            for (i, pixel) in actual.chunks_exact(4).enumerate() {
                let (x, y) = (i % 4, i / 4);
                let expected = if x == 0 {
                    [0.0, 0.0, 0.0, 255.0]
                } else if (1..3).contains(&x) && (1..3).contains(&y) {
                    if mode == BlendMode::Overlay {
                        reference_overlay([40, 80, 120, 255], [128, 128, 128, 128])
                    } else {
                        reference_lighten([40, 80, 120, 255], [128, 128, 128, 128])
                    }
                } else {
                    [40.0, 80.0, 120.0, 255.0]
                };
                assert_pixel(pixel, expected);
            }
        }
    }
}

fn effect_bitmap_black(b: &mut GlRenderBackend) -> CommandList {
    let image = bitmap(b, [0, 0, 0, 255]);
    let mut commands = CommandList::new();
    commands.render_bitmap(
        image,
        Transform {
            matrix: Matrix {
                a: 0.25,
                ..Default::default()
            },
            ..Default::default()
        },
        false,
        PixelSnapping::Never,
    );
    commands
}

fn reference_overlay(destination: [u8; 4], source: [u8; 4]) -> [f32; 4] {
    let sa = source[3] as f32 / 255.0;
    let da = destination[3] as f32 / 255.0;
    let mut result = [0.0; 4];
    for channel in 0..3 {
        let s = if sa == 0.0 {
            0.0
        } else {
            source[channel] as f32 / (255.0 * sa)
        };
        let d = if da == 0.0 {
            0.0
        } else {
            destination[channel] as f32 / (255.0 * da)
        };
        let blended = if d <= 0.5 {
            2.0 * s * d
        } else {
            1.0 - 2.0 * (1.0 - s) * (1.0 - d)
        };
        result[channel] = 255.0 * (sa * ((1.0 - da) * s + da * blended) + (1.0 - sa) * da * d);
    }
    result[3] = 255.0 * (sa + da * (1.0 - sa));
    result
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn overlay_composites_texture_instead_of_covering_background() {
    for quality in [StageQuality::High, StageQuality::Low] {
        let mut fixture = Fixture::new(quality);
        let b = &mut fixture.backend;
        for (destination, source) in [
            ([40, 128, 220, 255], [128, 128, 128, 255]), // Nearly neutral full screen gray.
            ([40, 128, 220, 255], [0, 0, 0, 255]),
            ([40, 128, 220, 255], [255, 255, 255, 255]),
            ([40, 128, 220, 255], [24, 72, 112, 128]),
            ([20, 64, 110, 128], [24, 72, 112, 128]), // Test both sides of the backdrop threshold.
            ([20, 64, 110, 128], [0, 0, 0, 0]),
            ([0, 0, 0, 0], [24, 72, 112, 128]),
        ] {
            let target = bitmap(b, destination);
            let mut commands = CommandList::new();
            let source_commands = effect(b, source);
            commands.blend(
                source_commands,
                RenderBlendMode::Builtin(BlendMode::Overlay),
            );
            let actual = pixels(b, target, commands);
            for pixel in actual.chunks_exact(4) {
                assert_pixel(pixel, reference_overlay(destination, source));
            }
            assert_eq!(b.scratch_texture_pool.len(), 1);
        }
    }
}

#[test]
#[ignore = "requires surfaceless EGL/GLES3"]
fn overlay_lighten_and_normal_restore_nested_bitmap_shader_state() {
    let mut fixture = Fixture::new(StageQuality::High);
    let b = &mut fixture.backend;
    let target = bitmap(b, [40, 80, 120, 255]);
    let light = effect(b, [128, 128, 128, 128]);
    let nested_overlay = effect(b, [0, 0, 0, 128]);
    let mut nested = CommandList::new();
    nested.blend(nested_overlay, RenderBlendMode::Builtin(BlendMode::Overlay));
    nested.commands.extend(light.commands);
    let mut commands = CommandList::new();
    commands.blend(nested, RenderBlendMode::Builtin(BlendMode::Lighten));
    let black = bitmap(b, [0, 0, 0, 255]);
    commands.render_bitmap(
        black,
        Transform {
            matrix: Matrix {
                a: 0.5,
                ..Default::default()
            },
            ..Default::default()
        },
        false,
        PixelSnapping::Never,
    );
    let mut shaded = [0; 4];
    for (channel, expected) in shaded
        .iter_mut()
        .zip(reference_overlay([40, 80, 120, 255], [0, 0, 0, 128]))
    {
        *channel = expected.round() as u8;
    }
    for (i, pixel) in pixels(b, target, commands).chunks_exact(4).enumerate() {
        let expected = if i % 4 < 2 {
            [0.0, 0.0, 0.0, 255.0]
        } else {
            reference_lighten(shaded, [128, 128, 128, 128])
        };
        assert_pixel(pixel, expected);
    }
}
