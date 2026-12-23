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

struct bdev {
	int fd;
	s64 pos;
	s64 align;
	char *bounce;
};

#define BDEV(dev) ((struct bdev *)(dev)->d_private)

static s64 full_pread(int fd, char *buf, s64 count, s64 off)
{
	s64 done = 0;

	while (done < count) {
		ssize_t n = pread(fd, buf + done, count - done, off + done);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (!n)
			break;
		done += n;
	}
	return done;
}

static int full_pwrite(int fd, const char *buf, s64 count, s64 off)
{
	s64 done = 0;

	while (done < count) {
		ssize_t n = pwrite(fd, buf + done, count - done, off + done);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (!n) {
			errno = EIO;
			return -1;
		}
		done += n;
	}
	return 0;
}

static s64 bdev_pread(struct ntfs_device *dev, void *buf, s64 count, s64 off)
{
	struct bdev *b = BDEV(dev);
	s64 done = 0;

	if (count < 0 || off < 0) {
		errno = EINVAL;
		return -1;
	}
	while (done < count) {
		s64 at = off + done;
		s64 skip = at % b->align;
		s64 want = count - done;
		s64 span, got;

		if (want > IO_CHUNK - skip)
			want = IO_CHUNK - skip;
		span = (skip + want + b->align - 1) / b->align * b->align;
		got = full_pread(b->fd, b->bounce, span, at - skip);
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
		if (skip && full_pread(b->fd, b->bounce, b->align,
				       at - skip) != b->align)
			goto short_read;
		if ((skip + want) % b->align && (tail || !skip) &&
		    full_pread(b->fd, b->bounce + tail, b->align,
			       at - skip + tail) != b->align)
			goto short_read;
		memcpy(b->bounce + skip, (const char *)buf + done, want);
		if (full_pwrite(b->fd, b->bounce, span, at - skip))
			return done ? done : -1;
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

static int bdev_sync(struct ntfs_device *dev)
{
	int fd = BDEV(dev)->fd;
	int ret;

	if (NDevReadOnly(dev))
		return 0;
#ifdef __APPLE__
	ret = ioctl(fd, DKIOCSYNCHRONIZECACHE);
	if (ret && errno == ENOTTY)
		ret = fcntl(fd, F_FULLFSYNC);
	/* Some USB bridges have no cache to flush and say so. */
	if (ret && (errno == ENOTSUP || errno == ENOTTY || errno == EINVAL))
		ret = 0;
#else
	ret = fsync(fd);
#endif
	if (!ret)
		NDevClearDirty(dev);
	return ret;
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
	if (posix_memalign((void **)&b->bounce, MEM_ALIGN,
			   IO_CHUNK + b->align)) {
		b->bounce = NULL;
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
	bdev_destroy(b);
	free(v);
	return ret;
}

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
		return neg_errno();
	return flush_metadata(v->vol);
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
	ntfs_inode *ni = ntfs_inode_open(v->vol, FILE_root);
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
		    !(ni = ntfs_inode_open(v->vol, MREF(ref)))) {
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

static int create(nb_vol *v, const char *path, mode_t type, ntfs_inode **out,
		  ntfs_inode **dir)
{
	ntfschar *name;
	int len;
	int ret = open_parent(v, path, TRUE, dir, &name, &len);

	if (ret)
		return ret;
	/*
	 * Look through the inode already open: the library caches closed inodes,
	 * and a second copy of the directory would leave a stale one there.
	 */
	errno = 0;
	if (lookup(*dir, name, len) != (u64)-1)
		ret = -EEXIST;
	else if (errno != ENOENT)
		ret = neg_errno();
	if (!ret) {
		errno = 0;
		*out = ntfs_create(*dir, const_cpu_to_le32(0), name, len, type);
		if (!*out)
			ret = neg_errno();
	}
	ntfs_free(name);
	if (ret) {
		ntfs_inode_close(*dir);
		return ret;
	}
	if (type == S_IFREG)
		(*out)->flags |= FILE_ATTR_ARCHIVE;
	NInoFileNameSetDirty(*out);
	NInoSetDirty(*out);
	return 0;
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
