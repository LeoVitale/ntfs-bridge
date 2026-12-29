/* Glue between the app and libntfs-3g. SPDX: GPL-2.0-or-later */
#include "config.h"

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>
#ifdef __APPLE__
#include <sys/disk.h>
#else
#include <linux/fs.h>
#endif

#include "types.h"
#include "attrib.h"
#include "cache.h"
#include "device.h"
#include "dir.h"
#include "inode.h"
#include "layout.h"
#include "logging.h"
#include "misc.h"
#include "ntfstime.h"
#include "unistr.h"
#include "volume.h"

#include "bridge.h"

#define IO_CHUNK (1024 * 1024)
#define MEM_ALIGN 4096
#define DIR_FLAG 0x10u /* FILE_ATTRIBUTE_DIRECTORY */

struct nb_vol {
	ntfs_volume *vol;
	int keep_dirty; /* volume was already dirty: only chkdsk may clear it */
};

static int neg_errno(void)
{
	return errno ? -errno : -EIO;
}

/* ------------------------------------------------------------------ */
/* Block device layer: raw macOS devices only take whole sectors.      */

/*
 * Raw devices have no system cache, and the library reads the same folder
 * indexes and file records over and over. Small reads go through this one.
 * Every write passes here too, so it is never out of date.
 */
#define LINE_SIZE 16384
#define LINES 2048

struct bdev {
	int fd;
	s64 pos;
	s64 align;
	char *bounce;
	char *lines;
	s64 *tags; /* line number on the device plus one, 0 if unused */
	int lost;    /* gone, or given up on. Nothing reaches it any more. */
	int unsaved; /* writes since the last completed flush */
	int failed_writes; /* in a row */
#ifdef NB_FAULTS
	nb_gate_cb gate;
	void *gate_ctx;
#endif
};

/*
 * A drive whose controller has hung refuses everything until it loses power.
 * Asking on and on does not help it, so after this many refusals we stop.
 * Reads do not count: one bad spot must not hide the other files.
 */
#define MAX_FAILED_WRITES 3

#ifdef NB_FAULTS
static _Thread_local nb_gate_cb next_gate;
static _Thread_local void *next_gate_ctx;
static _Thread_local s64 next_sector;

void nb_gate_next_open(nb_gate_cb gate, void *ctx, int64_t sector)
{
	next_gate = gate;
	next_gate_ctx = ctx;
	next_sector = sector;
}
#endif

/* Asked before every access to the device. A lost one is left alone. */
static int may_access(struct bdev *b, int what, const void *buf, s64 count,
		      s64 off)
{
	if (b->lost) {
		errno = ENXIO;
		return 0;
	}
#ifdef NB_FAULTS
	if (b->gate) {
		int err = b->gate(b->gate_ctx, what, buf, count, off);

		if (err) {
			errno = err;
			return 0;
		}
	}
#else
	(void)what;
	(void)buf;
	(void)count;
	(void)off;
#endif
	return 1;
}

#define BDEV(dev) ((struct bdev *)(dev)->d_private)

static void note_error(struct bdev *b)
{
	if (errno == ENXIO || errno == ENODEV)
		b->lost = 1;
}

static void note_failed_write(struct bdev *b)
{
	note_error(b);
	if (++b->failed_writes >= MAX_FAILED_WRITES)
		b->lost = 1;
}

static s64 full_pread(struct bdev *b, char *buf, s64 count, s64 off)
{
	s64 done = 0;

	if (!may_access(b, NB_READ, NULL, count, off)) {
		note_error(b);
		return -1;
	}
	while (done < count) {
		ssize_t n = pread(b->fd, buf + done, count - done,
				  off + done);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			note_error(b);
			return -1;
		}
		if (!n)
			break;
		done += n;
	}
	return done;
}

static int full_pwrite(struct bdev *b, const char *buf, s64 count, s64 off)
{
	s64 done = 0;

	if (!may_access(b, NB_WRITE, buf, count, off)) {
		note_failed_write(b);
		return -1;
	}
	/* Even a refused write may have reached the drive in part. */
	b->unsaved = 1;
	while (done < count) {
		ssize_t n = pwrite(b->fd, buf + done, count - done,
				   off + done);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			note_failed_write(b);
			return -1;
		}
		if (!n) {
			errno = EIO;
			note_failed_write(b);
			return -1;
		}
		done += n;
	}
	b->failed_writes = 0;
	return 0;
}

/* Returns -1 unless the whole range could be served. */
static int cached_pread(struct bdev *b, char *buf, s64 count, s64 off)
{
	while (count > 0) {
		s64 line = off / LINE_SIZE;
		s64 skip = off % LINE_SIZE;
		s64 n = LINE_SIZE - skip;
		char *data = b->lines + (line % LINES) * LINE_SIZE;
		s64 *tag = &b->tags[line % LINES];

		if (*tag != line + 1) {
			*tag = 0;
			/* fails at the very end of odd sized devices */
			if (full_pread(b, data, LINE_SIZE,
				       line * LINE_SIZE) != LINE_SIZE)
				return -1;
			*tag = line + 1;
		}
		if (n > count)
			n = count;
		memcpy(buf, data + skip, n);
		buf += n;
		off += n;
		count -= n;
	}
	return 0;
}

/* After a write; without data the range is forgotten instead. */
static void cache_update(struct bdev *b, const char *buf, s64 count, s64 off)
{
	while (count > 0) {
		s64 line = off / LINE_SIZE;
		s64 skip = off % LINE_SIZE;
		s64 n = LINE_SIZE - skip;

		if (n > count)
			n = count;
		if (b->tags[line % LINES] == line + 1) {
			if (buf)
				memcpy(b->lines + (line % LINES) * LINE_SIZE +
				       skip, buf, n);
			else
				b->tags[line % LINES] = 0;
		}
		if (buf)
			buf += n;
		off += n;
		count -= n;
	}
}

static s64 bdev_pread(struct ntfs_device *dev, void *buf, s64 count, s64 off)
{
	struct bdev *b = BDEV(dev);
	s64 done = 0;

	if (count < 0 || off < 0) {
		errno = EINVAL;
		return -1;
	}
	if (b->lost) {
		errno = ENXIO;
		return -1;
	}
	if (count <= 4 * LINE_SIZE && !cached_pread(b, buf, count, off))
		return count;
	while (done < count) {
		s64 at = off + done;
		s64 skip = at % b->align;
		s64 want = count - done;
		s64 span, got;

		if (want > IO_CHUNK - skip)
			want = IO_CHUNK - skip;
		span = (skip + want + b->align - 1) / b->align * b->align;
		got = full_pread(b, b->bounce, span, at - skip);
		if (got < 0)
			return done ? done : -1;
		got -= skip;
		if (got <= 0)
			break;
		if (got > want)
			got = want;
		memcpy((char *)buf + done, b->bounce + skip, got);
		done += got;
		if (got < want)
			break;
	}
	return done;
}

static int read_sector(struct bdev *b, char *buf, s64 off)
{
	if (!cached_pread(b, buf, b->align, off))
		return 0;
	return full_pread(b, buf, b->align, off) == b->align ? 0 : -1;
}

static s64 bdev_pwrite(struct ntfs_device *dev, const void *buf, s64 count,
		       s64 off)
{
	struct bdev *b = BDEV(dev);
	s64 done = 0;

	if (NDevReadOnly(dev)) {
		errno = EROFS;
		return -1;
	}
	if (count < 0 || off < 0) {
		errno = EINVAL;
		return -1;
	}
	if (b->lost) {
		errno = ENXIO;
		return -1;
	}
	NDevSetDirty(dev);
	while (done < count) {
		s64 at = off + done;
		s64 skip = at % b->align;
		s64 want = count - done;
		s64 span, tail;

		if (want > IO_CHUNK - skip)
			want = IO_CHUNK - skip;
		span = (skip + want + b->align - 1) / b->align * b->align;
		tail = span - b->align;
		/* keep the neighbours of a partly written sector */
		if (skip && read_sector(b, b->bounce, at - skip))
			goto short_read;
		if ((skip + want) % b->align && (tail || !skip) &&
		    read_sector(b, b->bounce + tail, at - skip + tail))
			goto short_read;
		memcpy(b->bounce + skip, (const char *)buf + done, want);
		if (full_pwrite(b, b->bounce, span, at - skip)) {
			int err = errno;

			cache_update(b, NULL, span, at - skip);
			errno = err;
			return done ? done : -1;
		}
		cache_update(b, b->bounce, span, at - skip);
		done += want;
	}
	return done;
short_read:
	if (!errno)
		errno = EIO;
	return done ? done : -1;
}

static int bdev_open(struct ntfs_device *dev, int flags)
{
	if (NDevOpen(dev)) {
		errno = EBUSY;
		return -1;
	}
	if ((flags & O_ACCMODE) == O_RDONLY)
		NDevSetReadOnly(dev);
	NDevSetOpen(dev);
	return 0;
}

/*
 * A drive that refuses to empty its cache may have lost any write it had
 * accepted, and a later success would only hide that. So it gets no second
 * chance.
 */
static int bdev_sync(struct ntfs_device *dev)
{
	struct bdev *b = BDEV(dev);
	int ret;

	if (NDevReadOnly(dev))
		return 0;
	if (!may_access(b, NB_FLUSH, NULL, 0, 0))
		ret = -1;
#ifdef __APPLE__
	else {
		ret = ioctl(b->fd, DKIOCSYNCHRONIZECACHE);
		if (ret && errno == ENOTTY)
			ret = fcntl(b->fd, F_FULLFSYNC);
	}
	/* Some USB bridges have no cache to flush and say so. */
	if (ret && (errno == ENOTSUP || errno == ENOTTY || errno == EINVAL))
		ret = 0;
#else
	else
		ret = fsync(b->fd);
#endif
	if (ret) {
		b->lost = 1;
		return ret;
	}
	b->unsaved = 0;
	NDevClearDirty(dev);
	return 0;
}

/* The descriptor belongs to nb_open/nb_close, not to the library. */
static int bdev_close(struct ntfs_device *dev)
{
	NDevClearOpen(dev);
	return 0;
}

static s64 bdev_seek(struct ntfs_device *dev, s64 offset, int whence)
{
	struct bdev *b = BDEV(dev);

	if (whence == SEEK_CUR)
		offset += b->pos;
	else if (whence != SEEK_SET) {
		errno = EINVAL;
		return -1;
	}
	if (offset < 0) {
		errno = EINVAL;
		return -1;
	}
	return b->pos = offset;
}

static s64 bdev_read(struct ntfs_device *dev, void *buf, s64 count)
{
	s64 n = bdev_pread(dev, buf, count, BDEV(dev)->pos);

	if (n > 0)
		BDEV(dev)->pos += n;
	return n;
}

static s64 bdev_write(struct ntfs_device *dev, const void *buf, s64 count)
{
	s64 n = bdev_pwrite(dev, buf, count, BDEV(dev)->pos);

	if (n > 0)
		BDEV(dev)->pos += n;
	return n;
}

static int bdev_stat(struct ntfs_device *dev, struct stat *buf)
{
	return fstat(BDEV(dev)->fd, buf);
}

static int bdev_ioctl(struct ntfs_device *dev, unsigned long request,
		      void *argp)
{
	if (BDEV(dev)->lost) {
		errno = ENXIO;
		return -1;
	}
	return ioctl(BDEV(dev)->fd, request, argp);
}

static struct ntfs_device_operations bdev_ops = {
	.open = bdev_open,
	.close = bdev_close,
	.seek = bdev_seek,
	.read = bdev_read,
	.write = bdev_write,
	.pread = bdev_pread,
	.pwrite = bdev_pwrite,
	.sync = bdev_sync,
	.stat = bdev_stat,
	.ioctl = bdev_ioctl,
};

static s64 sector_size(int fd)
{
	struct stat st;

	if (!fstat(fd, &st) && S_ISREG(st.st_mode))
		return 512;
#ifdef __APPLE__
	{
		uint32_t bs = 0;
		if (!ioctl(fd, DKIOCGETBLOCKSIZE, &bs) && bs)
			return bs;
	}
#else
	{
		int bs = 0;
		if (!ioctl(fd, BLKSSZGET, &bs) && bs > 0)
			return bs;
	}
#endif
	return 4096;
}

static void bdev_destroy(struct bdev *b)
{
	if (!b)
		return;
	close(b->fd);
	free(b->bounce);
	free(b->lines);
	free(b->tags);
	free(b);
}

/* ------------------------------------------------------------------ */
/* Volume                                                              */

int nb_open(int fd, int flags, nb_vol **out)
{
	struct ntfs_device *dev = NULL;
	struct bdev *b = NULL;
	nb_vol *v = NULL;
	ntfs_mount_flags mnt = NTFS_MNT_NONE;
	int ret;

	*out = NULL;
	ntfs_log_set_handler(ntfs_log_handler_null);

	b = calloc(1, sizeof(*b));
	v = calloc(1, sizeof(*v));
	if (!b || !v) {
		close(fd);
		free(b);
		free(v);
		return -ENOMEM;
	}
	b->fd = fd;
	b->align = sector_size(fd);
#ifdef NB_FAULTS
	b->gate = next_gate;
	b->gate_ctx = next_gate_ctx;
	if (next_sector)
		b->align = next_sector;
#endif
	if (posix_memalign((void **)&b->bounce, MEM_ALIGN,
			   IO_CHUNK + b->align)) {
		b->bounce = NULL;
		ret = -ENOMEM;
		goto fail;
	}
	b->tags = calloc(LINES, sizeof(*b->tags));
	/* large and untouched: takes memory only as it fills up */
	if (posix_memalign((void **)&b->lines, MEM_ALIGN,
			   (size_t)LINES * LINE_SIZE))
		b->lines = NULL;
	if (!b->tags || !b->lines) {
		ret = -ENOMEM;
		goto fail;
	}
	dev = ntfs_device_alloc("ntfs-volume", 0, &bdev_ops, b);
	if (!dev) {
		ret = neg_errno();
		goto fail;
	}
	if (flags & NB_RDONLY)
		mnt |= NTFS_MNT_RDONLY;
	if (flags & NB_FORCE)
		mnt |= NTFS_MNT_RECOVER;
	errno = 0;
	v->vol = ntfs_device_mount(dev, mnt);
	if (!v->vol) {
		if (errno == EPERM)
			ret = NB_E_HIBERNATED;
		else if (errno == EOPNOTSUPP)
			ret = NB_E_UNCLEAN;
		else
			ret = neg_errno();
		goto fail;
	}
	ntfs_create_lru_caches(v->vol);
	if (ntfs_volume_get_free_space(v->vol)) {
		ret = neg_errno();
		goto fail_mounted;
	}
	if (!(flags & NB_RDONLY) && (v->vol->flags & VOLUME_IS_DIRTY)) {
		if (!(flags & NB_FORCE)) {
			ret = NB_E_UNCLEAN;
			goto fail_mounted;
		}
		v->keep_dirty = 1;
	}
	*out = v;
	return 0;

fail_mounted:
	ntfs_umount(v->vol, FALSE);
	dev = NULL; /* released by ntfs_umount */
fail:
	if (dev)
		ntfs_device_free(dev);
	bdev_destroy(b);
	free(v);
	return ret;
}

int nb_close(nb_vol *v)
{
	struct bdev *b;
	int ret = 0;

	if (!v)
		return 0;
	b = BDEV(v->vol->dev);
	errno = 0;
	if (ntfs_umount(v->vol, FALSE))
		ret = neg_errno();
	if (b->unsaved)
		ret = NB_E_UNSAVED;
	bdev_destroy(b);
	free(v);
	return ret;
}

int nb_state(nb_vol *v)
{
	struct bdev *b = BDEV(v->vol->dev);

	return !b->lost ? NB_ALIVE : b->unsaved ? NB_UNSAVED : NB_GONE;
}

#ifdef NB_FAULTS
void nb_forget_cache(nb_vol *v)
{
	memset(BDEV(v->vol->dev)->tags, 0, LINES * sizeof(s64));
}
#endif

int nb_volume_info(nb_vol *v, nb_info *info)
{
	ntfs_volume *vol = v->vol;

	memset(info, 0, sizeof(*info));
	info->total = vol->nr_clusters * (s64)vol->cluster_size;
	info->free = vol->free_clusters * (s64)vol->cluster_size;
	info->readonly = NVolReadOnly(vol) ? 1 : 0;
	if (vol->vol_name)
		strncpy(info->label, vol->vol_name, sizeof(info->label) - 1);
	return 0;
}

static int flush_metadata(ntfs_volume *vol)
{
	ntfs_inode *inodes[] = { vol->lcnbmp_ni, vol->mft_ni,
				 vol->mftmirr_ni, vol->vol_ni };
	size_t i;

	for (i = 0; i < sizeof(inodes) / sizeof(inodes[0]); i++)
		if (inodes[i] && NInoDirty(inodes[i]) &&
		    ntfs_inode_sync(inodes[i]))
			return neg_errno();
	return vol->dev->d_ops->sync(vol->dev) ? neg_errno() : 0;
}

int nb_begin(nb_vol *v)
{
	errno = 0;
	if (NVolReadOnly(v->vol))
		return -EROFS;
	if (ntfs_volume_write_flags(v->vol, v->vol->flags | VOLUME_IS_DIRTY))
		return neg_errno();
	return flush_metadata(v->vol);
}

int nb_commit(nb_vol *v)
{
	int ret;

	errno = 0;
	ret = flush_metadata(v->vol);
	if (ret || v->keep_dirty)
		return ret;
	if (ntfs_volume_write_flags(v->vol, v->vol->flags & ~VOLUME_IS_DIRTY))
		ret = neg_errno();
	else
		ret = flush_metadata(v->vol);
	/* Not to be written along with later changes. */
	if (ret)
		ntfs_volume_write_flags(v->vol, v->vol->flags | VOLUME_IS_DIRTY);
	return ret;
}

/*
 * The library keeps closed inodes for reuse, together with a mark that
 * freezes their times once they were set by hand. Later writes would then not
 * be dated, so the mark is taken off. The values set stay in the inode.
 */
static ntfs_inode *open_inode(ntfs_volume *vol, u64 ref)
{
	ntfs_inode *ni = ntfs_inode_open(vol, MREF(ref));

	if (ni)
		clear_nino_flag(ni, TimesSet);
	return ni;
}

/* ------------------------------------------------------------------ */
/* Paths                                                               */

/*
 * Same rule as Windows: "A.txt" and "a.txt" are one name. The exact spelling
 * is tried first because Linux can leave both in one directory. The library's
 * own ignore-case mode is not used: it also lowercases names when listing.
 */
static u64 lookup(ntfs_inode *dir, const ntfschar *name, int len)
{
	u64 ref = ntfs_inode_lookup_by_name(dir, name, len);

	if (ref == (u64)-1 && errno == ENOENT) {
		NVolClearCaseSensitive(dir->vol);
		ref = ntfs_inode_lookup_by_name(dir, name, len);
		NVolSetCaseSensitive(dir->vol);
	}
	return ref;
}

/*
 * Walks the path without the library's path cache, which is keyed by exact
 * spelling and would go stale when names differ only in case.
 */
static ntfs_inode *open_path(nb_vol *v, const char *path)
{
	ntfs_inode *ni = open_inode(v->vol, FILE_root);
	char *copy = strdup(path);
	char *save = NULL;
	char *part;
	int err = 0;

	if (!ni || !copy) {
		err = EIO;
		goto out;
	}
	for (part = strtok_r(copy, "/", &save); part;
	     part = strtok_r(NULL, "/", &save)) {
		ntfschar *name = NULL;
		ntfs_inode *dir = ni;
		int len;
		u64 ref;

		if (!(dir->mrec->flags & MFT_RECORD_IS_DIRECTORY)) {
			err = ENOENT;
			break;
		}
		if (dir->flags & FILE_ATTR_REPARSE_POINT) {
			err = EOPNOTSUPP;
			break;
		}
		errno = 0;
		len = ntfs_mbstoucs(part, &name);
		if (len <= 0 || len > NTFS_MAX_NAME_LEN) {
			ntfs_free(name);
			err = ENOENT;
			break;
		}
		ref = lookup(dir, name, len);
		err = ref == (u64)-1 ? (errno ? errno : EIO) : 0;
		ntfs_free(name);
		if (err)
			break;
		ni = NULL;
		if (ntfs_inode_close(dir) ||
		    !(ni = open_inode(v->vol, ref))) {
			err = EIO;
			break;
		}
	}
out:
	free(copy);
	if (err) {
		if (ni)
			ntfs_inode_close(ni);
		ni = NULL;
	}
	errno = err;
	return ni;
}

/* Splits "/a/b" into the open directory "/a" and the UTF-16 name "b". */
static int open_parent(nb_vol *v, const char *path, BOOL creating,
		       ntfs_inode **dir, ntfschar **name, int *len)
{
	char *copy, *slash;
	int ret = 0;

	*dir = NULL;
	*name = NULL;
	errno = 0;
	copy = strdup(path);
	if (!copy)
		return -ENOMEM;
	slash = strrchr(copy, '/');
	if (!slash || !slash[1]) {
		ret = -EINVAL;
		goto out;
	}
	*len = ntfs_mbstoucs(slash + 1, name);
	if (*len <= 0 || *len > NTFS_MAX_NAME_LEN) {
		ret = NB_E_BADNAME;
		goto out;
	}
	if (creating && ntfs_forbidden_names(v->vol, *name, *len, TRUE)) {
		ret = NB_E_BADNAME;
		goto out;
	}
	*slash = 0;
	*dir = open_path(v, copy);
	if (!*dir)
		ret = neg_errno();
	else if (!((*dir)->mrec->flags & MFT_RECORD_IS_DIRECTORY))
		ret = -ENOTDIR;
	else if ((*dir)->flags & FILE_ATTR_REPARSE_POINT)
		ret = NB_E_REPARSE;
	else if ((*dir)->mft_no < FILE_first_user &&
		 (*dir)->mft_no != FILE_root)
		ret = -EPERM;
out:
	free(copy);
	if (ret) {
		if (*dir)
			ntfs_inode_close(*dir);
		ntfs_free(*name);
		*dir = NULL;
		*name = NULL;
	}
	return ret;
}

#define EPOCH_DIFF 116444736000000000LL

static s64 to_unix_ms(ntfs_time t)
{
	return (sle64_to_cpu(t) - EPOCH_DIFF) / 10000;
}

static void fill_stat(ntfs_inode *ni, nb_stat *st)
{
	memset(st, 0, sizeof(*st));
	st->attrs = le32_to_cpu(ni->flags);
	st->mtime_ms = to_unix_ms(ni->last_data_change_time);
	if (ni->mrec->flags & MFT_RECORD_IS_DIRECTORY) {
		st->kind = NB_DIR;
		st->attrs |= DIR_FLAG;
	} else
		st->size = ni->data_size;
	if (ni->flags & FILE_ATTR_REPARSE_POINT)
		st->kind = NB_SPECIAL;
}

int nb_lookup(nb_vol *v, const char *path, nb_stat *st)
{
	ntfs_inode *ni = open_path(v, path);

	if (!ni)
		return neg_errno();
	fill_stat(ni, st);
	ntfs_inode_close(ni);
	return 0;
}

struct names {
	struct { char *name; MFT_REF ref; } *items;
	size_t len, cap;
};

static int collect(void *ctx, const ntfschar *name, const int name_len,
		   const int name_type, const s64 pos, const MFT_REF mref,
		   const unsigned dt_type)
{
	struct names *n = ctx;
	char *mb = NULL;

	(void)pos;
	(void)dt_type;
	if (name_type == FILE_NAME_DOS || MREF(mref) < FILE_first_user)
		return 0;
	if (name_len == 1 && name[0] == const_cpu_to_le16('.'))
		return 0;
	if (name_len == 2 && name[0] == const_cpu_to_le16('.') &&
	    name[1] == const_cpu_to_le16('.'))
		return 0;
	if (ntfs_ucstombs(name, name_len, &mb, 0) < 0)
		return errno == ENOMEM ? -1 : 0;
	if (n->len == n->cap) {
		size_t cap = n->cap ? n->cap * 2 : 64;
		void *p = realloc(n->items, cap * sizeof(*n->items));
		if (!p) {
			ntfs_free(mb);
			errno = ENOMEM;
			return -1;
		}
		n->items = p;
		n->cap = cap;
	}
	n->items[n->len].name = mb;
	n->items[n->len++].ref = mref;
	return 0;
}

int nb_list(nb_vol *v, const char *path, nb_dir_cb cb, void *ctx)
{
	struct names n = { 0 };
	ntfs_inode *ni = open_path(v, path);
	s64 pos = 0;
	size_t i;
	int ret = 0;

	if (!ni)
		return neg_errno();
	if (!(ni->mrec->flags & MFT_RECORD_IS_DIRECTORY))
		ret = -ENOTDIR;
	else if (ni->flags & FILE_ATTR_REPARSE_POINT)
		ret = NB_E_REPARSE;
	else if (ntfs_readdir(ni, &pos, &n, collect))
		ret = neg_errno();
	ntfs_inode_close(ni);

	for (i = 0; i < n.len; i++) {
		if (!ret) {
			nb_stat st;
			ntfs_inode *child = ntfs_inode_open(v->vol,
							    n.items[i].ref);
			if (child) {
				fill_stat(child, &st);
				ntfs_inode_close(child);
			} else {
				/* show a damaged entry, but do not touch it */
				memset(&st, 0, sizeof(st));
				st.kind = NB_SPECIAL;
			}
			if (cb(ctx, n.items[i].name, &st))
				ret = -ECANCELED;
		}
		ntfs_free(n.items[i].name);
	}
	free(n.items);
	return ret;
}

int nb_read(nb_vol *v, const char *path, nb_sink_cb cb, void *ctx)
{
	ntfs_attr *na = NULL;
	ntfs_inode *ni = open_path(v, path);
	char *buf = NULL;
	s64 pos = 0;
	int ret = 0;

	if (!ni)
		return neg_errno();
	if (ni->flags & FILE_ATTR_REPARSE_POINT) {
		ret = NB_E_REPARSE;
		goto out;
	}
	if (ni->mrec->flags & MFT_RECORD_IS_DIRECTORY) {
		ret = -EISDIR;
		goto out;
	}
	na = ntfs_attr_open(ni, AT_DATA, AT_UNNAMED, 0);
	buf = malloc(IO_CHUNK);
	if (!na || !buf) {
		ret = neg_errno();
		goto out;
	}
	if (NAttrEncrypted(na)) {
		ret = -EACCES;
		goto out;
	}
	while (pos < na->data_size) {
		s64 want = na->data_size - pos;
		s64 n;

		if (want > IO_CHUNK)
			want = IO_CHUNK;
		errno = 0;
		n = ntfs_attr_pread(na, pos, want, buf);
		if (n <= 0) {
			ret = neg_errno();
			break;
		}
		if (cb(ctx, buf, n)) {
			ret = -ECANCELED;
			break;
		}
		pos += n;
	}
out:
	free(buf);
	if (na)
		ntfs_attr_close(na);
	ntfs_inode_close(ni);
	return ret;
}

/* ------------------------------------------------------------------ */
/* Changes                                                             */

static int name_exists(nb_vol *v, const char *path)
{
	ntfs_inode *ni = open_path(v, path);

	if (ni) {
		ntfs_inode_close(ni);
		return -EEXIST;
	}
	return errno == ENOENT ? 0 : neg_errno();
}

/* Dot files are hidden on a Mac; make Explorer hide them as well. */
static void set_hidden(ntfs_inode *ni, BOOL hidden)
{
	if (hidden)
		ni->flags |= FILE_ATTR_HIDDEN;
	else
		ni->flags &= ~FILE_ATTR_HIDDEN;
	NInoFileNameSetDirty(ni);
	NInoSetDirty(ni);
}

static int create_in(ntfs_inode *dir, ntfschar *name, int len, mode_t type,
		     ntfs_inode **out)
{
	/*
	 * Look through the inode already open: the library caches closed inodes,
	 * and a second copy of the directory would leave a stale one there.
	 */
	errno = 0;
	if (lookup(dir, name, len) != (u64)-1)
		return -EEXIST;
	if (errno != ENOENT)
		return neg_errno();
	errno = 0;
	*out = ntfs_create(dir, const_cpu_to_le32(0), name, len, type);
	if (!*out)
		return neg_errno();
	if (type == S_IFREG)
		(*out)->flags |= FILE_ATTR_ARCHIVE;
	NInoFileNameSetDirty(*out);
	NInoSetDirty(*out);
	return 0;
}

static int create(nb_vol *v, const char *path, mode_t type, ntfs_inode **out,
		  ntfs_inode **dir)
{
	ntfschar *name;
	int len;
	int ret = open_parent(v, path, TRUE, dir, &name, &len);

	if (ret)
		return ret;
	ret = create_in(*dir, name, len, type, out);
	ntfs_free(name);
	if (ret)
		ntfs_inode_close(*dir);
	return ret;
}

static int close_created(ntfs_inode *ni, ntfs_inode *dir)
{
	int ret = 0;

	errno = 0;
	if (ntfs_inode_close_in_dir(ni, dir))
		ret = neg_errno();
	ntfs_inode_update_times(dir, NTFS_UPDATE_MCTIME);
	if (ntfs_inode_close(dir) && !ret)
		ret = neg_errno();
	return ret;
}

int nb_mkdir(nb_vol *v, const char *path)
{
	ntfs_inode *ni, *dir;
	int ret = create(v, path, S_IFDIR, &ni, &dir);

	return ret ? ret : close_created(ni, dir);
}

int nb_write_new(nb_vol *v, const char *path, int64_t size_hint,
		 int64_t mtime_ms, nb_source_cb cb, void *ctx)
{
	ntfs_inode *ni, *dir;
	ntfs_attr *na = NULL;
	char *buf = NULL;
	s64 pos = 0;
	int ret, cret;

	ret = create(v, path, S_IFREG, &ni, &dir);
	if (ret)
		return ret;
	/*
	 * Finish the directory entry first and reopen the file, so that the
	 * parent is not held open during a long copy.
	 */
	ret = close_created(ni, dir);
	if (ret)
		goto undo;
	ni = open_path(v, path);
	if (!ni) {
		ret = neg_errno();
		goto undo;
	}
	na = ntfs_attr_open(ni, AT_DATA, AT_UNNAMED, 0);
	buf = malloc(IO_CHUNK);
	if (!na || !buf) {
		ret = neg_errno();
		goto close;
	}
	/* Reserve the space up front: less fragmentation, early ENOSPC. */
	errno = 0;
	if (size_hint > 65536 && ntfs_attr_truncate_solid(na, size_hint)) {
		ret = neg_errno();
		goto close;
	}
	for (;;) {
		s64 got = cb(ctx, buf, IO_CHUNK);
		s64 done = 0;

		if (got < 0) {
			ret = -ECANCELED;
			goto close;
		}
		if (!got)
			break;
		while (done < got) {
			s64 n;

			errno = 0;
			n = ntfs_attr_pwrite(na, pos + done, got - done,
					     buf + done);
			if (n <= 0) {
				ret = neg_errno();
				goto close;
			}
			done += n;
		}
		pos += got;
	}
	errno = 0;
	if (na->data_size != pos && ntfs_attr_truncate(na, pos))
		ret = neg_errno();
	if (!ret && (na->data_flags & ATTR_COMPRESSION_MASK) &&
	    ntfs_attr_pclose(na))
		ret = neg_errno();
close:
	free(buf);
	if (na)
		ntfs_attr_close(na);
	if (!ret) {
		u64 times[3];

		times[0] = times[1] = times[2] =
			(u64)(mtime_ms * 10000 + EPOCH_DIFF);
		if (ntfs_inode_set_times(ni, (const char *)times,
					 sizeof(times), 0))
			ret = neg_errno();
	}
	errno = 0;
	cret = ntfs_inode_close(ni) ? neg_errno() : 0;
	if (!ret)
		ret = cret;
	if (!ret)
		return 0;
undo:
	nb_remove(v, path);
	return ret;
}

int nb_remove(nb_vol *v, const char *path)
{
	ntfs_inode *ni, *dir;
	ntfschar *name;
	int len, ret;

	ni = open_path(v, path);
	if (!ni)
		return neg_errno();
	if (ni->mft_no < FILE_first_user) {
		ntfs_inode_close(ni);
		return -EPERM;
	}
	ret = open_parent(v, path, FALSE, &dir, &name, &len);
	if (ret) {
		ntfs_inode_close(ni);
		return ret;
	}
	errno = 0;
	/* always closes both inodes */
	if (ntfs_delete(v->vol, path, ni, dir, name, len))
		ret = neg_errno();
	ntfs_free(name);
	return ret;
}

int nb_rename(nb_vol *v, const char *from, const char *to)
{
	ntfs_inode *ni, *dir;
	ntfschar *name;
	int len, ret;

	ret = name_exists(v, to);
	if (ret)
		return ret;
	ni = open_path(v, from);
	if (!ni)
		return neg_errno();
	if (ni->mft_no < FILE_first_user) {
		ntfs_inode_close(ni);
		return -EPERM;
	}
	ret = open_parent(v, to, TRUE, &dir, &name, &len);
	if (ret) {
		ntfs_inode_close(ni);
		return ret;
	}
	errno = 0;
	if (ntfs_link(ni, dir, name, len))
		ret = neg_errno();
	else
		ntfs_inode_update_times(dir, NTFS_UPDATE_MCTIME);
	ntfs_free(name);
	/* dir first: syncing ni looks its name up in the parent index */
	if (ntfs_inode_close(dir) && !ret)
		ret = neg_errno();
	if (ntfs_inode_close(ni) && !ret)
		ret = neg_errno();
	if (ret)
		return ret;
	ret = nb_remove(v, from);
	if (ret)
		nb_remove(v, to);
	return ret;
}

/* ------------------------------------------------------------------ */
/* Access by file reference, for the network file system Finder mounts. */

static ntfs_inode *open_ref(nb_vol *v, uint64_t ref)
{
	ntfs_inode *ni;

	if (MREF(ref) < FILE_first_user && MREF(ref) != FILE_root) {
		errno = EPERM;
		return NULL;
	}
	errno = 0;
	ni = open_inode(v->vol, ref);
	if (!ni) {
		if (errno == ENOENT || errno == EINVAL || !errno)
			errno = ESTALE;
		return NULL;
	}
	/* The record may have been given to another file since. */
	if (MSEQNO(ref) != le16_to_cpu(ni->mrec->sequence_number)) {
		ntfs_inode_close(ni);
		errno = ESTALE;
		return NULL;
	}
	return ni;
}

static int open_dir_ref(nb_vol *v, uint64_t ref, ntfs_inode **out)
{
	ntfs_inode *ni = open_ref(v, ref);
	int ret = 0;

	*out = NULL;
	if (!ni)
		return neg_errno();
	if (ni->flags & FILE_ATTR_REPARSE_POINT)
		ret = NB_E_REPARSE;
	else if (!(ni->mrec->flags & MFT_RECORD_IS_DIRECTORY))
		ret = -ENOTDIR;
	if (ret) {
		ntfs_inode_close(ni);
		return ret;
	}
	*out = ni;
	return 0;
}

static int to_name(nb_vol *v, const char *mb, BOOL creating, ntfschar **name,
		   int *len)
{
	*name = NULL;
	*len = ntfs_mbstoucs(mb, name);
	if (*len > 0 && *len <= NTFS_MAX_NAME_LEN &&
	    !(creating && ntfs_forbidden_names(v->vol, *name, *len, TRUE)))
		return 0;
	ntfs_free(*name);
	*name = NULL;
	return NB_E_BADNAME;
}

uint64_t nb_root(nb_vol *v)
{
	ntfs_inode *ni = open_inode(v->vol, FILE_root);
	uint64_t ref = MK_MREF(FILE_root, FILE_root);

	if (ni) {
		ref = MK_MREF(FILE_root, le16_to_cpu(ni->mrec->sequence_number));
		ntfs_inode_close(ni);
	}
	return ref;
}

int nb_node_get(nb_vol *v, uint64_t ref, nb_node *out)
{
	ntfs_inode *ni = open_ref(v, ref);
	ntfs_attr_search_ctx *ctx;
	nb_stat st;
	int ret = 0;

	if (!ni)
		return neg_errno();
	memset(out, 0, sizeof(*out));
	fill_stat(ni, &st);
	out->size = st.size;
	out->attrs = st.attrs;
	out->kind = st.kind;
	out->allocated = st.kind == NB_FILE ? ni->allocated_size : 0;
	out->created = sle64_to_cpu(ni->creation_time);
	out->modified = sle64_to_cpu(ni->last_data_change_time);
	out->changed = sle64_to_cpu(ni->last_mft_change_time);
	out->accessed = sle64_to_cpu(ni->last_access_time);
	out->parent = ref;
	ctx = ntfs_attr_get_search_ctx(ni, NULL);
	if (!ctx) {
		ret = neg_errno();
	} else {
		if (!ntfs_attr_lookup(AT_FILE_NAME, AT_UNNAMED, 0,
				      CASE_SENSITIVE, 0, NULL, 0, ctx)) {
			FILE_NAME_ATTR *fn = (FILE_NAME_ATTR *)
				((u8 *)ctx->attr +
				 le16_to_cpu(ctx->attr->value_offset));
			out->parent = le64_to_cpu(fn->parent_directory);
		}
		ntfs_attr_put_search_ctx(ctx);
	}
	ntfs_inode_close(ni);
	return ret;
}

int nb_child(nb_vol *v, uint64_t dir, const char *mb, uint64_t *ref)
{
	ntfs_inode *ni;
	ntfschar *name;
	int len;
	int ret = to_name(v, mb, FALSE, &name, &len);

	if (ret)
		return -ENOENT;
	ret = open_dir_ref(v, dir, &ni);
	if (!ret) {
		errno = 0;
		*ref = lookup(ni, name, len);
		if (*ref == (u64)-1)
			ret = neg_errno();
		else if (MREF(*ref) < FILE_first_user)
			ret = -ENOENT; /* $MFT and friends stay out of sight */
		ntfs_inode_close(ni);
	}
	ntfs_free(name);
	return ret;
}

int nb_children(nb_vol *v, uint64_t dir, nb_ref_cb cb, void *ctx)
{
	struct names n = { 0 };
	ntfs_inode *ni;
	s64 pos = 0;
	size_t i;
	int ret = open_dir_ref(v, dir, &ni);

	if (ret)
		return ret;
	errno = 0;
	if (ntfs_readdir(ni, &pos, &n, collect))
		ret = neg_errno();
	ntfs_inode_close(ni);
	for (i = 0; i < n.len; i++) {
		if (!ret && cb(ctx, n.items[i].name, n.items[i].ref))
			ret = -ECANCELED;
		ntfs_free(n.items[i].name);
	}
	free(n.items);
	return ret;
}

/* Opens the contents of a regular file. */
static int open_data(nb_vol *v, uint64_t ref, ntfs_inode **ni, ntfs_attr **na)
{
	int ret = 0;

	*na = NULL;
	*ni = open_ref(v, ref);
	if (!*ni)
		return neg_errno();
	if ((*ni)->flags & FILE_ATTR_REPARSE_POINT)
		ret = NB_E_REPARSE;
	else if ((*ni)->mrec->flags & MFT_RECORD_IS_DIRECTORY)
		ret = -EISDIR;
	else {
		errno = 0;
		*na = ntfs_attr_open(*ni, AT_DATA, AT_UNNAMED, 0);
		if (!*na)
			ret = neg_errno();
		else if (NAttrEncrypted(*na)) {
			ntfs_attr_close(*na);
			ret = -EACCES;
		}
	}
	if (ret)
		ntfs_inode_close(*ni);
	return ret;
}

static int close_changed(ntfs_inode *ni, ntfs_attr *na, int ret)
{
	errno = 0;
	if ((na->data_flags & ATTR_COMPRESSION_MASK) && ntfs_attr_pclose(na) &&
	    !ret)
		ret = neg_errno();
	ntfs_attr_close(na);
	ni->flags |= FILE_ATTR_ARCHIVE;
	ntfs_inode_update_times(ni, NTFS_UPDATE_MCTIME);
	NInoFileNameSetDirty(ni);
	errno = 0;
	if (ntfs_inode_close(ni) && !ret)
		ret = neg_errno();
	return ret;
}

int64_t nb_pread(nb_vol *v, uint64_t ref, void *buf, size_t len, int64_t off)
{
	ntfs_inode *ni;
	ntfs_attr *na;
	size_t done = 0;
	int ret = open_data(v, ref, &ni, &na);

	if (ret)
		return ret;
	while (done < len && off + (s64)done < na->data_size) {
		s64 n;

		errno = 0;
		n = ntfs_attr_pread(na, off + done, len - done,
				    (char *)buf + done);
		if (n < 0)
			ret = neg_errno();
		if (n <= 0)
			break;
		done += n;
	}
	ntfs_attr_close(na);
	ntfs_inode_close(ni);
	return ret ? ret : (int64_t)done;
}

int nb_pwrite(nb_vol *v, uint64_t ref, const void *buf, size_t len,
	      int64_t off)
{
	ntfs_inode *ni;
	ntfs_attr *na;
	size_t done = 0;
	int ret = open_data(v, ref, &ni, &na);

	if (ret)
		return ret;
	while (done < len) {
		s64 n;

		errno = 0;
		n = ntfs_attr_pwrite(na, off + done, len - done,
				     (const char *)buf + done);
		if (n <= 0) {
			ret = neg_errno();
			break;
		}
		done += n;
	}
	return close_changed(ni, na, ret);
}

int nb_truncate(nb_vol *v, uint64_t ref, int64_t size)
{
	ntfs_inode *ni;
	ntfs_attr *na;
	int ret = open_data(v, ref, &ni, &na);

	if (ret)
		return ret;
	errno = 0;
	if (na->data_size != size && ntfs_attr_truncate(na, size))
		ret = neg_errno();
	return close_changed(ni, na, ret);
}

/* Times are in NTFS units; zero leaves one as it is. */
int nb_set_times(nb_vol *v, uint64_t ref, int64_t modified, int64_t accessed)
{
	ntfs_inode *ni = open_ref(v, ref);
	u64 times[3];
	int ret = 0;

	if (!ni)
		return neg_errno();
	times[0] = sle64_to_cpu(ni->creation_time);
	times[1] = modified ? modified
			    : sle64_to_cpu(ni->last_data_change_time);
	times[2] = accessed ? accessed : sle64_to_cpu(ni->last_access_time);
	errno = 0;
	if (ntfs_inode_set_times(ni, (const char *)times, sizeof(times), 0))
		ret = neg_errno();
	if (ntfs_inode_close(ni) && !ret)
		ret = neg_errno();
	return ret;
}

int nb_create_at(nb_vol *v, uint64_t dir, const char *mb, int is_dir,
		 uint64_t *ref)
{
	ntfs_inode *dir_ni, *ni;
	ntfschar *name;
	int len;
	int ret = to_name(v, mb, TRUE, &name, &len);

	if (ret)
		return ret;
	ret = open_dir_ref(v, dir, &dir_ni);
	if (!ret) {
		ret = create_in(dir_ni, name, len, is_dir ? S_IFDIR : S_IFREG,
				&ni);
		if (ret) {
			ntfs_inode_close(dir_ni);
		} else {
			*ref = MK_MREF(ni->mft_no,
				       le16_to_cpu(ni->mrec->sequence_number));
			if (mb[0] == '.')
				set_hidden(ni, TRUE);
			ret = close_created(ni, dir_ni);
		}
	}
	ntfs_free(name);
	return ret;
}

int nb_remove_at(nb_vol *v, uint64_t dir, const char *mb)
{
	ntfs_inode *dir_ni, *ni;
	ntfschar *name;
	u64 ref;
	int len;
	int ret = to_name(v, mb, FALSE, &name, &len);

	if (ret)
		return -ENOENT;
	ret = open_dir_ref(v, dir, &dir_ni);
	if (ret)
		goto out;
	errno = 0;
	ref = lookup(dir_ni, name, len);
	ni = NULL;
	if (ref == (u64)-1 || !(ni = open_ref(v, ref)) ||
	    ni->mft_no < FILE_first_user) {
		ret = ni ? -EPERM : neg_errno();
		if (ni)
			ntfs_inode_close(ni);
		ntfs_inode_close(dir_ni);
		goto out;
	}
	errno = 0;
	/* always closes both inodes */
	if (ntfs_delete(v->vol, NULL, ni, dir_ni, name, len))
		ret = neg_errno();
out:
	ntfs_free(name);
	return ret;
}

int nb_move_at(nb_vol *v, uint64_t from_dir, const char *from, uint64_t to_dir,
	       const char *to)
{
	ntfs_inode *dir_ni, *ni;
	ntfschar *name;
	uint64_t ref;
	int len;
	int ret = nb_child(v, from_dir, from, &ref);

	if (ret)
		return ret;
	ret = to_name(v, to, TRUE, &name, &len);
	if (ret)
		return ret;
	ret = open_dir_ref(v, to_dir, &dir_ni);
	if (ret)
		goto out;
	errno = 0;
	if (lookup(dir_ni, name, len) != (u64)-1)
		ret = -EEXIST;
	else if (errno != ENOENT)
		ret = neg_errno();
	ni = NULL;
	if (!ret && !(ni = open_ref(v, ref)))
		ret = neg_errno();
	if (ret) {
		ntfs_inode_close(dir_ni);
		goto out;
	}
	errno = 0;
	if (ntfs_link(ni, dir_ni, name, len))
		ret = neg_errno();
	else
		ntfs_inode_update_times(dir_ni, NTFS_UPDATE_MCTIME);
	/* Editors save to a dot file and rename it over the original. */
	if (!ret && (from[0] == '.') != (to[0] == '.'))
		set_hidden(ni, to[0] == '.');
	/* dir first: syncing ni looks its name up in the parent index */
	if (ntfs_inode_close(dir_ni) && !ret)
		ret = neg_errno();
	if (ntfs_inode_close(ni) && !ret)
		ret = neg_errno();
	if (!ret) {
		ret = nb_remove_at(v, from_dir, from);
		if (ret)
			nb_remove_at(v, to_dir, to);
	}
out:
	ntfs_free(name);
	return ret;
}
