/* Small, stable ABI between Rust and libntfs-3g. SPDX: GPL-2.0-or-later */
#ifndef NTFS_BRIDGE_H
#define NTFS_BRIDGE_H
#include <stddef.h>
#include <stdint.h>

typedef struct nb_vol nb_vol;

enum { NB_RDONLY = 1, NB_FORCE = 2 };

/* Every function returns 0 or a negative code: -errno, or one of these. */
enum {
	NB_E_UNCLEAN = -10001,	  /* journal not clean, or volume marked dirty */
	NB_E_HIBERNATED = -10002, /* Windows still holds cached metadata */
	NB_E_REPARSE = -10003,	  /* symlink, junction, cloud or compact file */
	NB_E_BADNAME = -10004,	  /* name not allowed on Windows */
};

enum { NB_FILE = 0, NB_DIR = 1, NB_SPECIAL = 2 };

typedef struct {
	int64_t size;
	int64_t mtime_ms; /* Unix epoch, milliseconds */
	uint32_t attrs;	  /* FILE_ATTRIBUTE_* */
	int32_t kind;
} nb_stat;

typedef struct {
	int64_t total;
	int64_t free;
	int32_t readonly;
	char label[512];
} nb_info;

/* Return non-zero to stop. */
typedef int (*nb_dir_cb)(void *ctx, const char *name, const nb_stat *st);
typedef int (*nb_sink_cb)(void *ctx, const void *buf, size_t len);
/* Returns bytes produced, 0 at the end, negative to abort. */
typedef int64_t (*nb_source_cb)(void *ctx, void *buf, size_t cap);

/* Takes ownership of fd, also on failure. */
int nb_open(int fd, int flags, nb_vol **out);
int nb_close(nb_vol *v);
int nb_volume_info(nb_vol *v, nb_info *info);

/* Bracket every group of changes. The volume carries the NTFS dirty flag in
 * between, so Windows checks it if the drive is pulled out half way. */
int nb_begin(nb_vol *v);
int nb_commit(nb_vol *v);

int nb_lookup(nb_vol *v, const char *path, nb_stat *st);
int nb_list(nb_vol *v, const char *path, nb_dir_cb cb, void *ctx);
int nb_read(nb_vol *v, const char *path, nb_sink_cb cb, void *ctx);
int nb_mkdir(nb_vol *v, const char *path);
int nb_write_new(nb_vol *v, const char *path, int64_t size_hint,
		 int64_t mtime_ms, nb_source_cb cb, void *ctx);
int nb_rename(nb_vol *v, const char *from, const char *to);
int nb_remove(nb_vol *v, const char *path); /* file or empty directory */

#endif
