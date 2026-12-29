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
	NB_E_UNSAVED = -10005,	  /* closed, but the last changes may be missing */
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
/* Once lost, a drive stays lost and is not touched again, not even to close it.
 * NB_UNSAVED: writes it had accepted may be missing. */
enum { NB_ALIVE = 0, NB_GONE = 1, NB_UNSAVED = 2 };
int nb_state(nb_vol *v);
int nb_volume_info(nb_vol *v, nb_info *info);

/* Bracket every group of changes. The volume carries the NTFS dirty flag in
 * between, so Windows checks it if the drive is pulled out half way. Changes
 * are held in memory for a while: either call makes all of them so far safe,
 * and nb_begin may be repeated for that. */
int nb_begin(nb_vol *v);
int nb_commit(nb_vol *v);
/* No change is held for longer than this, in seconds. The next one sees to
 * that, but after the last one the caller has to. */
extern const int nb_max_held;
/* Hands the changes to the drive, which may still keep them in its cache: what
 * fsync does on a Mac's own disk. */
int nb_write_back(nb_vol *v);
/* Makes all changes safe, without a word on whether more follow. */
int nb_save(nb_vol *v);

int nb_lookup(nb_vol *v, const char *path, nb_stat *st);
int nb_list(nb_vol *v, const char *path, nb_dir_cb cb, void *ctx);
int nb_read(nb_vol *v, const char *path, nb_sink_cb cb, void *ctx);
int nb_mkdir(nb_vol *v, const char *path);
int nb_write_new(nb_vol *v, const char *path, int64_t size_hint,
		 int64_t mtime_ms, nb_source_cb cb, void *ctx);
int nb_rename(nb_vol *v, const char *from, const char *to);
int nb_remove(nb_vol *v, const char *path); /* file or empty directory */

/* The same volume by file reference: record number plus a sequence number that
 * changes when the record is reused, which gives -ESTALE. */
typedef struct {
	int64_t size;
	int64_t allocated;
	int64_t created; /* 100 ns units since 1601 */
	int64_t modified;
	int64_t changed;
	int64_t accessed;
	uint64_t parent;
	uint32_t attrs;
	int32_t kind;
} nb_node;

typedef int (*nb_ref_cb)(void *ctx, const char *name, uint64_t ref);

uint64_t nb_root(nb_vol *v);
int nb_node_get(nb_vol *v, uint64_t ref, nb_node *out);
int nb_child(nb_vol *v, uint64_t dir, const char *name, uint64_t *ref);
int nb_children(nb_vol *v, uint64_t dir, nb_ref_cb cb, void *ctx);
int64_t nb_pread(nb_vol *v, uint64_t ref, void *buf, size_t len, int64_t off);
int nb_pwrite(nb_vol *v, uint64_t ref, const void *buf, size_t len,
	      int64_t off);
int nb_truncate(nb_vol *v, uint64_t ref, int64_t size);
int nb_set_times(nb_vol *v, uint64_t ref, int64_t modified, int64_t accessed);
int nb_create_at(nb_vol *v, uint64_t dir, const char *name, int is_dir,
		 uint64_t *ref);
int nb_remove_at(nb_vol *v, uint64_t dir, const char *name);
/* Fails if the new name is taken. */
int nb_move_at(nb_vol *v, uint64_t from_dir, const char *from, uint64_t to_dir,
	       const char *to);

/* What reaches the device. */
enum { NB_READ = 0, NB_WRITE = 1, NB_FLUSH = 2 };

#ifdef NB_FAULTS
/* For tests: sees every access to the device before it happens, and refuses it
 * by returning an errno. Applies to volumes this thread opens from now on.
 * A sector size other than 0 replaces that of the device. */
typedef int (*nb_gate_cb)(void *ctx, int what, const void *buf, int64_t len,
			  int64_t off);
void nb_gate_next_open(nb_gate_cb gate, void *ctx, int64_t sector);
/* Makes the next reads come from the device again. */
void nb_forget_cache(nb_vol *v);
#endif

#endif
