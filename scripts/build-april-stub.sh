#!/usr/bin/env sh
# Build a minimal stub libaprilasr.so for static analysis and CI clippy checks
# when the native April ASR runtime library is not installed.
set -eu

out_dir="${1:?usage: build-april-stub.sh <output-dir>}"
mkdir -p "$out_dir"

"${CC:-cc}" -shared -fPIC -xc - -o "$out_dir/libaprilasr.so" <<'C_EOF'
#include <stddef.h>
#include <stdint.h>

int g_loglevel = 0;

typedef struct {
    uint8_t data[16];
} AprilSpeakerID;

typedef struct {
    AprilSpeakerID speaker;
    void *handler;
    void *userdata;
    int flags;
} AprilConfig;

void aam_api_init(int version) {
    (void)version;
}

void *aam_create_model(const char *model_path) {
    (void)model_path;
    return NULL;
}

size_t aam_get_sample_rate(void *model) {
    (void)model;
    return 16000;
}

void aam_free(void *model) {
    (void)model;
}

void *aas_create_session(void *model, AprilConfig config) {
    (void)model;
    (void)config;
    return NULL;
}

void aas_feed_pcm16(void *session, int16_t *pcm16, size_t short_count) {
    (void)session;
    (void)pcm16;
    (void)short_count;
}

void aas_flush(void *session) {
    (void)session;
}

void aas_free(void *session) {
    (void)session;
}
C_EOF
