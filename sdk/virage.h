/* SPDX-License-Identifier: GPL-3.0-or-later
 *
 * virage.h - how a port hands the mapped title to the VIrage DLL.
 * https://github.com/VIrage-bench/VIrage (docs/development.md)
 *
 * Title build 1.0.2.1 (game_scarlett_master.exe), Windows x64.
 *
 * Order of calls, all on the port's own thread, never under the loader lock:
 *   1. LoadLibraryW the DLL (virage.dll, or BenchFlight.asi until #49).
 *   2. Optional: virage_expect_title_mapped(VIRAGE_PORT_HEADER_VERSION).
 *      Callback-only mode: the DLL then never sets its entry gate and waits
 *      for step 4, so nothing writes the title before the port.
 *   3. Map the title and write the port's own patches.
 *   4. virage_on_title_mapped(&info), once, before the title's first
 *      instruction and before its TLS callbacks run.
 *
 * The DLL writes title code only inside the ranges listed in
 * virage-patched-ranges.txt (same folder). Keep the port's hooks out of them.
 */
#ifndef VIRAGE_H
#define VIRAGE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define VIRAGE_PORT_HEADER_VERSION 1u

typedef struct VirageTitleInfo {
    uint32_t struct_size;      /* sizeof(VirageTitleInfo), at least 32 */
    uint32_t version;          /* 1 */
    void *image_base;          /* where the title image is mapped */
    uint64_t image_size;       /* at least the PE SizeOfImage of the build */
    const uint16_t *exe_path;  /* may be NULL; the DLL never reads it */
} VirageTitleInfo;

/* A size check that C++, C11 and older C (MSVC without /std:c11) accept. */
#if defined(__cplusplus) || (defined(__STDC_VERSION__) && __STDC_VERSION__ >= 202311L)
static_assert(sizeof(VirageTitleInfo) == 32, "VirageTitleInfo is 32 bytes");
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
_Static_assert(sizeof(VirageTitleInfo) == 32, "VirageTitleInfo is 32 bytes");
#else
typedef char virage_title_info_size_check[(sizeof(VirageTitleInfo) == 32) ? 1 : -1];
#endif

/* Status of virage_on_title_mapped. */
#define VIRAGE_TITLE_READY 0      /* title prepared (direct boot if requested) */
#define VIRAGE_TITLE_NOT_READY 1  /* invalid descriptor or image not ready */
#define VIRAGE_TITLE_FAILED 2     /* preparation failed; the title runs unpatched */
/* Any call to virage_on_title_mapped, whatever it returns, ends the DLL's
 * wait in callback-only mode: after VIRAGE_TITLE_NOT_READY the DLL does not
 * wait for another call (it then finds the title on its own). */

/* Returns 0 if header_version is supported (mode set), 1 if not, 2 on an
 * internal error (the mode may be set; call virage_on_title_mapped anyway). */
typedef int32_t (*virage_expect_title_mapped_fn)(uint32_t header_version);

/* Returns one of the VIRAGE_TITLE_* statuses above. */
typedef int32_t (*virage_on_title_mapped_fn)(const VirageTitleInfo *info);

/* Optional, any time after LoadLibraryW: a pre-exit callback. When the DLL
 * ends the game after an unattended run (TerminateProcess, exit code 0, 21
 * or 22), it first calls this once, on a thread of its own, and waits at
 * most VIRAGE_PRE_EXIT_TIMEOUT_MS for it to return: flush the port's own
 * files there. It runs after run_NN.json and report.html are written, so what
 * is flushed here is not in them. callback and context must stay valid until
 * cleared or the process exits. A NULL callback clears it. Returns 0, or 2 on
 * an internal error. */
#define VIRAGE_PRE_EXIT_TIMEOUT_MS 5000u
typedef void (*virage_pre_exit_callback)(uint32_t exit_code, void *context);
typedef int32_t (*virage_set_pre_exit_callback_fn)(virage_pre_exit_callback callback,
                                                    void *context);

/* Look them up with GetProcAddress: "virage_expect_title_mapped",
 *   "virage_on_title_mapped", "virage_set_pre_exit_callback".
 * victory_on_title_mapped and kelvaroq_on_title_mapped are the same call. */

#ifdef __cplusplus
}
#endif

#endif /* VIRAGE_H */
