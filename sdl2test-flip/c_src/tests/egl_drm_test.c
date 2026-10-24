// From the repository root:
// cc -std=gnu11 -Wall -Wextra -Werror -ffunction-sections -fdata-sections -I c_inc sdl2test-flip/c_src/tests/egl_drm_test.c -Wl,--gc-sections -o /tmp/egl_drm_test
#include <stdbool.h>
#include <string.h>
#include "../egl_drm.c"

struct gbm_bo {
    uint32_t id;
    bool locked;
    void *data;
};

static struct gbm_bo buffers[2];
static struct gbm_bo *scanout, *queued, *rendered;
static drmModeCrtc saved_crtc;
static drmModeConnector saved_connector;
static bool fail_swap, fail_fb, fail_set, fail_flip, fail_restore;
static int poll_interrupts, poll_timeout, event_interrupts;
static unsigned flips, sets, releases, destroys;

static struct gbm_bo *find_bo(uint32_t fb)
{
    for (unsigned i = 0; i < 2; i++) {
        if (buffers[i].id == fb) return &buffers[i];
    }
    assert(!"Unknown framebuffer");
    return NULL;
}

EGLBoolean eglSwapBuffers(EGLDisplay d, EGLSurface s)
{
    (void)d; (void)s;
    return !fail_swap;
}
EGLint eglGetError(void) { return EGL_BAD_SURFACE; }
struct gbm_bo *gbm_surface_lock_front_buffer(struct gbm_surface *s)
{
    (void)s;
    assert(rendered && !rendered->locked);
    rendered->locked = true;
    return rendered;
}
void gbm_surface_release_buffer(struct gbm_surface *s, struct gbm_bo *bo)
{
    (void)s;
    assert(bo && bo->locked);
    assert(bo != scanout && bo != queued);
    bo->locked = false;
    releases++;
}
void *gbm_bo_get_user_data(struct gbm_bo *bo) { return bo->data; }
void gbm_bo_set_user_data(struct gbm_bo *bo, void *data,
                         void (*destroy)(struct gbm_bo *, void *))
{
    (void)destroy; bo->data = data;
}
uint32_t gbm_bo_get_width(struct gbm_bo *bo) { (void)bo; return 640; }
uint32_t gbm_bo_get_height(struct gbm_bo *bo) { (void)bo; return 480; }
uint32_t gbm_bo_get_bpp(struct gbm_bo *bo) { (void)bo; return 32; }
uint32_t gbm_bo_get_stride(struct gbm_bo *bo) { (void)bo; return 2560; }
union gbm_bo_handle gbm_bo_get_handle(struct gbm_bo *bo)
{
    union gbm_bo_handle h = { .u32 = bo->id }; return h;
}
int drmModeAddFB(int fd, uint32_t width, uint32_t height, uint8_t depth,
                 uint8_t bpp, uint32_t pitch, uint32_t handle, uint32_t *id)
{
    (void)fd; (void)width; (void)height; (void)depth; (void)bpp; (void)pitch;
    if (fail_fb) { errno = ENOMEM; return -1; }
    *id = handle; return 0;
}
int drmModeRmFB(int fd, uint32_t id) { (void)fd; (void)id; return 0; }
int drmModeSetCrtc(int fd, uint32_t id, uint32_t fb, uint32_t x,
                   uint32_t y, uint32_t *connectors, int count, drmModeModeInfoPtr mode)
{
    (void)fd; (void)id; (void)x; (void)y; (void)connectors; (void)count; (void)mode;
    if (fail_set || (fb == 999 && fail_restore)) { errno = ENOENT; return -1; }
    sets++;
    scanout = fb == 0 || fb == 999 ? NULL : find_bo(fb);
    queued = NULL;
    if (scanout) assert(scanout->locked);
    return 0;
}
int drmModePageFlip(int fd, uint32_t crtc_id, uint32_t fb, uint32_t flags, void *data)
{
    (void)fd; (void)crtc_id; (void)data;
    assert(flags == DRM_MODE_PAGE_FLIP_EVENT);
    assert(!queued);
    if (fail_flip) { errno = EBUSY; return -1; }
    queued = find_bo(fb);
    assert(queued != scanout && queued->locked);
    flips++;
    return 0;
}
int poll(struct pollfd *fds, nfds_t count, int timeout)
{
    assert(count == 1 && timeout > 0);
    if (poll_interrupts) { poll_interrupts--; errno = EINTR; return -1; }
    if (poll_timeout) return 0;
    assert(queued && queued->locked);
    fds[0].revents = POLLIN;
    return 1;
}
int drmHandleEvent(int fd, drmEventContextPtr context)
{
    if (event_interrupts) { event_interrupts--; errno = EINTR; return -1; }
    assert(queued);
    scanout = queued;
    queued = NULL;
    context->page_flip_handler(fd, 0, 0, 0, NULL);
    return 0;
}
EGLBoolean eglMakeCurrent(EGLDisplay d, EGLSurface a, EGLSurface b, EGLContext c)
{ (void)d; (void)a; (void)b; (void)c; return EGL_TRUE; }
EGLBoolean eglDestroyContext(EGLDisplay d, EGLContext c)
{ (void)d; (void)c; return EGL_TRUE; }
EGLBoolean eglDestroySurface(EGLDisplay d, EGLSurface s)
{ (void)d; (void)s; return EGL_TRUE; }
EGLBoolean eglTerminate(EGLDisplay d) { (void)d; return EGL_TRUE; }
void gbm_surface_destroy(struct gbm_surface *s)
{
    (void)s;
    assert(!scanout && !queued);
    assert(!buffers[0].locked && !buffers[1].locked);
    destroys++;
}
void gbm_device_destroy(struct gbm_device *d) { (void)d; }
void drmModeFreeCrtc(drmModeCrtcPtr p) { (void)p; }
void drmModeFreeEncoder(drmModeEncoderPtr p) { (void)p; }
void drmModeFreeConnector(drmModeConnectorPtr p) { (void)p; }
void drmModeFreeResources(drmModeResPtr p) { (void)p; }

static void reset(void)
{
    memset(buffers, 0, sizeof buffers);
    buffers[0].id = 1; buffers[1].id = 2;
    scanout = queued = rendered = NULL;
    s_current_bo = s_next_bo = NULL;
    s_page_flip_pending = 0;
    fail_swap = fail_fb = fail_set = fail_flip = fail_restore = false;
    poll_interrupts = poll_timeout = event_interrupts = 0;
    flips = sets = releases = destroys = 0;
    saved_crtc = (drmModeCrtc){ .crtc_id = 42, .buffer_id = 999, .mode_valid = 1 };
    saved_connector = (drmModeConnector){ .connector_id = 43 };
    crtc = &saved_crtc; connector = &saved_connector;
    g_device_fd = -1;
}

static void draw(void)
{
    if (scanout) assert(scanout->locked);
    if (queued) assert(queued->locked);
    rendered = NULL;
    for (unsigned i = 0; i < 2; i++) {
        if (!buffers[i].locked) { rendered = &buffers[i]; break; }
    }
    // The renderer needs a free back buffer before issuing GL draw commands.
    assert(rendered && rendered != scanout && rendered != queued);
}

int main(void)
{
    reset();
    for (unsigned i = 0; i < 120; i++) {
        assert(prepare_output_flip() == 0);
        draw();
        assert(display_output_flip() == 0);
        assert(scanout && scanout->locked);
        if (i == 0) assert(flips == 0 && sets == 1 && releases == 0);
        else assert(queued && queued->locked);
    }
    poll_interrupts = event_interrupts = 1;
    assert(prepare_output_flip() == 0);
    assert(!queued && s_current_bo == scanout && scanout->locked);
    clean();
    assert(destroys == 1 && releases == 120);

    reset(); draw(); fail_set = true;
    assert(display_output_flip() < 0);
    assert(!s_current_bo && !buffers[0].locked);

    reset(); draw(); fail_fb = true;
    assert(display_output_flip() < 0);
    assert(!s_current_bo && !buffers[0].locked);

    reset(); draw(); assert(display_output_flip() == 0);
    draw(); fail_flip = true;
    assert(display_output_flip() < 0);
    assert(scanout == &buffers[0] && scanout->locked);
    assert(!s_next_bo && !s_page_flip_pending && !buffers[1].locked);
    fail_swap = true;
    assert(display_output_flip() < 0);
    assert(scanout->locked);
    fail_restore = true;
    clean();
    assert(!scanout && destroys == 1);

    reset(); draw(); assert(display_output_flip() == 0);
    draw(); assert(display_output_flip() == 0);
    poll_timeout = 1;
    assert(prepare_output_flip() < 0);
    assert(scanout->locked && queued->locked && releases == 0);
    // Cleanup detaches scanout even when the final event cannot be drained.
    clean();
    assert(!scanout && !queued && destroys == 1);
    reset(); draw(); assert(display_output_flip() == 0);
    draw(); assert(display_output_flip() == 0);
    poll_timeout = 1; fail_set = true;
    clean();
    assert(scanout->locked && queued->locked && releases == 0 && destroys == 0);

    puts("egl_drm lifecycle tests passed");
    return 0;
}
