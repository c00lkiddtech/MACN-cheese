/* C ABI for linking macn-play in-process on IPADN+ (iOS). */
#ifndef MACN_PLAY_H
#define MACN_PLAY_H
#ifdef __cplusplus
extern "C" {
#endif
typedef void (*macn_play_emit_cb)(const char *json_line, void *ctx);
/* argv_json: JSON array of strings. env_json: JSON object of extra env vars, or NULL. */
int macn_play_run(const char *argv_json, const char *env_json, macn_play_emit_cb emit, void *ctx);
void macn_play_cancel(void);
#ifdef __cplusplus
}
#endif
#endif
