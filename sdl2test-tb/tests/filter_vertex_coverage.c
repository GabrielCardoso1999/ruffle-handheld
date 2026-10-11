/* Headless GLES regression for filter quad coverage and UV orientation.
 * From the repository root:
 * cc sdl2test-tb/tests/filter_vertex_coverage.c -o /tmp/filter-vertex-coverage -lEGL -lGLESv2
 * EGL_PLATFORM=surfaceless LIBGL_ALWAYS_SOFTWARE=1 /tmp/filter-vertex-coverage sdl2test-tb/shaders/filter_*.vert
 */
#include <EGL/egl.h>
#include <GLES3/gl3.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void require(int ok, const char *message) {
    if (!ok) { fprintf(stderr, "%s (GL error %#x)\n", message, glGetError()); exit(1); }
}

static char *read_file(const char *path) {
    FILE *f = fopen(path, "rb");
    require(f != NULL, "Cannot open shader");
    fseek(f, 0, SEEK_END);
    long length = ftell(f);
    rewind(f);
    char *text = calloc((size_t)length + 1, 1);
    require(text != NULL, "Cannot allocate shader source");
    require(fread(text, 1, (size_t)length, f) == (size_t)length, "Cannot read shader");
    fclose(f);
    return text;
}

static GLuint compile(GLenum kind, const char *source) {
    GLuint shader = glCreateShader(kind);
    glShaderSource(shader, 1, &source, NULL);
    glCompileShader(shader);
    GLint ok;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[4096]; glGetShaderInfoLog(shader, sizeof(log), NULL, log);
        fprintf(stderr, "%s\n", log);
    }
    require(ok, "Shader compilation failed");
    return shader;
}

/* Exercise permanently attached targets with the production copy shader.
 * Alternating targets must preserve all RGBA pixels without attachment changes.
 */
static void check_target_switching(void) {
    char *vertex_source = read_file("sdl2test-tb/shaders/filter_common.vert");
    char *fragment_source = read_file("sdl2test-tb/shaders/filter_color_matrix.frag");
    GLuint vertex = compile(GL_VERTEX_SHADER, vertex_source);
    GLuint pixel = compile(GL_FRAGMENT_SHADER, fragment_source);
    GLuint program = glCreateProgram();
    glAttachShader(program, vertex); glAttachShader(program, pixel); glLinkProgram(program);
    GLint linked; glGetProgramiv(program, GL_LINK_STATUS, &linked);
    require(linked, "Copy program link failed");
    glUseProgram(program);
    const GLfloat identity[] = {1,0,0,0,0, 0,1,0,0,0, 0,0,1,0,0, 0,0,0,1,0};
    glUniform1fv(glGetUniformLocation(program, "color_matrix"), 20, identity);
    glUniform1i(glGetUniformLocation(program, "texture_sampler"), 0);
    GLint position = glGetAttribLocation(program, "position");
    GLint uv = glGetAttribLocation(program, "uv");
    glEnableVertexAttribArray((GLuint)position);
    glEnableVertexAttribArray((GLuint)uv);
    glVertexAttribPointer((GLuint)position, 2, GL_FLOAT, GL_FALSE, 4*sizeof(GLfloat), (void *)0);
    glVertexAttribPointer((GLuint)uv, 2, GL_FLOAT, GL_FALSE, 4*sizeof(GLfloat), (void *)(2*sizeof(GLfloat)));
    unsigned char seed[8*8*4], output[8*8*4];
    for (int i = 0; i < 64; i++) {
        seed[i*4] = (unsigned char)(i*3);
        seed[i*4+1] = (unsigned char)(i*2);
        seed[i*4+2] = (unsigned char)i;
        seed[i*4+3] = 255;
        if (i % 7 == 0) memset(&seed[i*4], 0, 4);
    }
    GLuint textures[2], targets[2];
    glGenTextures(2, textures); glGenFramebuffers(2, targets);
    glActiveTexture(GL_TEXTURE0);
    for (int i = 0; i < 2; i++) {
        glBindTexture(GL_TEXTURE_2D, textures[i]);
        glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, 8, 8, 0, GL_RGBA, GL_UNSIGNED_BYTE, i ? NULL : seed);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        glBindFramebuffer(GL_FRAMEBUFFER, targets[i]);
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, textures[i], 0);
        require(glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE, "Color target incomplete");
    }
    for (int pass = 0; pass < 6; pass++) {
        glBindFramebuffer(GL_FRAMEBUFFER, targets[(pass+1)%2]);
        glBindTexture(GL_TEXTURE_2D, textures[pass%2]);
        glDrawArrays(GL_TRIANGLE_FAN, 0, 4);
    }
    glReadPixels(0, 0, 8, 8, GL_RGBA, GL_UNSIGNED_BYTE, output);
    require(glGetError() == GL_NO_ERROR, "Target switching GL error");
    for (size_t i = 0; i < sizeof(seed); i++) {
        require(abs(seed[i]-output[i]) <= 1, "Target switching changed RGBA pixels");
    }
    puts("Permanent color target switching: PASS (6 passes, RGBA preserved)");
    /* An evicted framebuffer must not invalidate its independently owned texture. */
    for (int pass = 0; pass < 6; pass++) {
        int destination = (pass + 1) % 2;
        glDeleteFramebuffers(1, &targets[destination]);
        glGenFramebuffers(1, &targets[destination]);
        glBindFramebuffer(GL_FRAMEBUFFER, targets[destination]);
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D,
            textures[destination], 0);
        require(glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE,
            "Recreated color target incomplete");
        glBindTexture(GL_TEXTURE_2D, textures[pass % 2]);
        glDrawArrays(GL_TRIANGLE_FAN, 0, 4);
    }
    glReadPixels(0, 0, 8, 8, GL_RGBA, GL_UNSIGNED_BYTE, output);
    require(glGetError() == GL_NO_ERROR, "Framebuffer eviction GL error");
    for (size_t i = 0; i < sizeof(seed); i++) {
        require(abs(seed[i] - output[i]) <= 1, "Framebuffer eviction changed texture pixels");
    }
    puts("Color target eviction: PASS (6 recreations, RGBA preserved)");
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    glDeleteFramebuffers(2, targets); glDeleteTextures(2, textures);
    glUseProgram(0); glDeleteProgram(program); glDeleteShader(vertex); glDeleteShader(pixel);
    free(vertex_source); free(fragment_source);
}

int main(int argc, char **argv) {
    require(argc > 1, "Pass filter vertex shader paths");
    EGLDisplay display = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    require(eglInitialize(display, NULL, NULL), "EGL initialization failed");
    require(eglBindAPI(EGL_OPENGL_ES_API), "Cannot select GLES");
    const EGLint attributes[] = {
        EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE
    };
    EGLConfig config; EGLint count;
    require(eglChooseConfig(display, attributes, &config, 1, &count) && count == 1, "No GLES3 config");
    const EGLint surface_attributes[] = {EGL_WIDTH, 8, EGL_HEIGHT, 8, EGL_NONE};
    const EGLint context_attributes[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
    EGLSurface surface = eglCreatePbufferSurface(display, config, surface_attributes);
    EGLContext context = eglCreateContext(display, config, EGL_NO_CONTEXT, context_attributes);
    require(eglMakeCurrent(display, surface, surface, context), "Cannot make context current");
    GLuint vao, buffer;
    glGenVertexArrays(1, &vao); glBindVertexArray(vao);
    glGenBuffers(1, &buffer); glBindBuffer(GL_ARRAY_BUFFER, buffer);
    const GLfloat vertices[] = {0,0,0,0, 1,0,1,0, 1,1,1,1, 0,1,0,1};
    glBufferData(GL_ARRAY_BUFFER, sizeof(vertices), vertices, GL_STATIC_DRAW);
    glViewport(0, 0, 8, 8);
    glDisable(GL_BLEND); glDisable(GL_DITHER);
    for (int file = 1; file < argc; file++) {
        char *source = read_file(argv[file]);
        /* filter_composite uses uniforms rather than the backend's quad attributes. */
        if (strstr(source, "uniform vec2 u_position")) { free(source); continue; }
        const char *varying = strstr(source, "out vec2 frag_source_uv") ? "frag_source_uv" : "frag_uv";
        char fragment[512];
        snprintf(fragment, sizeof(fragment), "#version 300 es\nprecision highp float;\nin vec2 %s;\nout vec4 color;\nvoid main(){color=vec4(%s,0.0,1.0);}\n", varying, varying);
        GLuint vertex = compile(GL_VERTEX_SHADER, source);
        GLuint pixel = compile(GL_FRAGMENT_SHADER, fragment);
        GLuint program = glCreateProgram();
        glAttachShader(program, vertex); glAttachShader(program, pixel); glLinkProgram(program);
        GLint linked; glGetProgramiv(program, GL_LINK_STATUS, &linked);
        require(linked, "Program link failed"); glUseProgram(program);
        const char *names[] = {"position", "uv", "source_uv", "blur_uv", "blur_uv_left", "blur_uv_right"};
        for (size_t i = 0; i < sizeof(names)/sizeof(names[0]); i++) {
            GLint location = glGetAttribLocation(program, names[i]);
            if (location < 0) continue;
            glEnableVertexAttribArray((GLuint)location);
            glVertexAttribPointer((GLuint)location, 2, GL_FLOAT, GL_FALSE, 4*sizeof(GLfloat),
                (const void *)(i == 0 ? 0 : 2*sizeof(GLfloat)));
        }
        /* A conspicuous sentinel reveals any pixels the pass fails to overwrite. */
        glClearColor(1, 0, 1, 1); glClear(GL_COLOR_BUFFER_BIT);
        glDrawArrays(GL_TRIANGLE_FAN, 0, 4);
        unsigned char pixels[8*8*4];
        glReadPixels(0, 0, 8, 8, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
        require(glGetError() == GL_NO_ERROR, "GL rendering failed");
        int failures = 0;
        for (int y = 0; y < 8; y++) for (int x = 0; x < 8; x++) {
            unsigned char *p = &pixels[(y*8+x)*4];
            int r = (int)(((x + 0.5)/8)*255 + 0.5);
            int g = (int)(((y + 0.5)/8)*255 + 0.5);
            if (abs(p[0]-r)>1 || abs(p[1]-g)>1 || p[2]!=0 || p[3]!=255) failures++;
        }
        printf("%s: %s (%d/64 incorrect pixels)\n", argv[file], failures ? "FAIL" : "PASS", failures);
        require(failures == 0, "Filter must cover every pixel and preserve offscreen UV orientation");
        glDeleteProgram(program); glDeleteShader(vertex); glDeleteShader(pixel); free(source);
    }
    check_target_switching();
    glDeleteBuffers(1, &buffer); glDeleteVertexArrays(1, &vao);
    eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(display, context); eglDestroySurface(display, surface); eglTerminate(display);
    return 0;
}
