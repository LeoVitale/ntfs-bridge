/* Glue between the app and libntfs-3g. SPDX: GPL-2.0-or-later */
#include "config.h"

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "types.h"
#include "attrib.h"
#include "bitmap.h"
#include "cache.h"
#include "device.h"
#include "dir.h"
#include "inode.h"
#include "layout.h"
#include "logging.h"
#include "misc.h"
#include "mst.h"
#include "ntfstime.h"
#include "runlist.h"
#include "security.h"
#include "unistr.h"
#include "volume.h"

#include "blocks.h"
#include "bridge.h"

#define IO_CHUNK (1024 * 1024)
#define DIR_FLAG 0x10u /* FILE_ATTRIBUTE_DIRECTORY */

struct nb_vol {
	ntfs_volume *vol;
	int keep_dirty; /* volume was already dirty: only chkdsk may clear it */
	int marked;     /* dirty mark is on the device, and out of its cache */
};

static int neg_errno(void)
{
	return errno ? -errno : -EIO;
}

/* ------------------------------------------------------------------ */
/* The device as the library wants it. blocks.c does the work.         */

struct run {
	s64 lcn, count;
};
#define MAX_GONE 65536
#define MAX_TAKEN 64

struct bdev {
	struct blocks *blocks;
	s64 pos;
	int mounting;
	/* The file being written, to tell its contents from the records and
	 * indexes that the library writes on the way. */
	const ntfs_attr *file;

	/*
	 * Clusters given up since the last flush. Until the device is sure to
	 * know that they were, nothing else may be put there: a power cut would
	 * bring a deleted file back with the contents of another. So the bitmap
	 * goes on saying that they are in use.
	 */
	ntfs_volume *vol; /* NULL until mounted */
	struct run *gone;
	int ngone;
	s64 gone_clusters;
	s64 gone_before; /* the change being made */
	int gone_full;
	int releasing;

	/* Clusters taken by the change being made. Something is put there at
	 * once, so the last few places are enough. */
	struct run taken[MAX_TAKEN];
	int ntaken;
};

#define BDEV(dev) ((struct bdev *)(dev)->d_private)
#define BLOCKS(vol) (BDEV((vol)->dev)->blocks)

/* Contents of a file, or anything in a place that was free until now: nothing
 * on the device points there yet, so it goes first. */
static int goes_first(const struct bdev *b, s64 off)
{
	const runlist_element *r = b->file ? b->file->rl : NULL;
	s64 lcn;
	int i;

	if (!b->vol)
		return 0;
	lcn = off >> b->vol->cluster_size_bits;
	for (; r && r->length; r++)
		if (r->lcn >= 0 && lcn >= r->lcn && lcn < r->lcn + r->length)
			return 1;
	for (i = 0; i < b->ntaken && i < MAX_TAKEN; i++)
		if (lcn >= b->taken[i].lcn &&
		    lcn < b->taken[i].lcn + b->taken[i].count)
			return 1;
	return 0;
}

static s64 bdev_pread(struct ntfs_device *dev, void *buf, s64 count, s64 off)
{
	return blocks_read(BDEV(dev)->blocks, buf, count, off);
}

/* The cluster that the first bit here stands for, -1 if this is not in the
 * bitmap of clusters. */
static s64 in_bitmap(const ntfs_volume *vol, s64 off)
{
	const runlist_element *r = vol->lcnbmp_na ? vol->lcnbmp_na->rl : NULL;
	int bits = vol->cluster_size_bits;
	s64 lcn = off >> bits;

	for (; r && r->length; r++)
		if (r->lcn >= 0 && lcn >= r->lcn && lcn < r->lcn + r->length)
			return (off + ((r->vcn - r->lcn) << bits)) * 8;
	return -1;
}

/* Adds a cluster to a list, which starts over when it is full. */
static void add(struct run *runs, int *n, int max, s64 lcn)
{
	struct run *last = *n ? &runs[(*n - 1) % max] : NULL;

	if (last && last->lcn + last->count == lcn) {
		last->count++;
	} else {
		runs[*n % max].lcn = lcn;
		runs[(*n)++ % max].count = 1;
	}
}

static s64 write_bitmap(struct bdev *b, const u8 *buf, s64 count, s64 off,
			s64 lcn)
{
	u8 old[1024], now[1024];
	s64 done, n, i, first;
	int room;

	for (done = 0; done < count; done += n) {
		n = count - done < (s64)sizeof(old) ? count - done
						    : (s64)sizeof(old);
		if (blocks_read(b->blocks, old, n, off + done) != n)
			return -1;
		/* a byte has four runs at most */
		room = b->ngone + n * 4 <= MAX_GONE;
		b->gone_full |= !room;
		for (i = 0; i < n; i++)
			now[i] = buf[done + i] | (room ? old[i] : 0);
		if (blocks_write(b->blocks, now, n, off + done, 0) != n)
			return -1;
		first = lcn + done * 8;
		/* Behind the last cluster the bits may say anything. */
		for (i = 0; i < n * 8 && first + i < b->vol->nr_clusters; i++) {
			u8 mask = 1 << i % 8;
			int was = old[i / 8] & mask, is = buf[done + i / 8] & mask;

			if (old[i / 8] == buf[done + i / 8]) {
				i |= 7;
			} else if (room && was && !is) {
				add(b->gone, &b->ngone, MAX_GONE, first + i);
				b->gone_clusters++;
			} else if (!was && is) {
				add(b->taken, &b->ntaken, MAX_TAKEN, first + i);
			}
		}
	}
	return count;
}

static s64 bdev_pwrite(struct ntfs_device *dev, const void *buf, s64 count,
		       s64 off)
{
	struct bdev *b = BDEV(dev);
	s64 lcn;

	if (NDevReadOnly(dev)) {
		errno = EROFS;
		return -1;
	}
	NDevSetDirty(dev);
	if (b->vol && !b->releasing && (lcn = in_bitmap(b->vol, off)) >= 0)
		return write_bitmap(b, buf, count, off, lcn);
	return blocks_write(b->blocks, buf, count, off, goes_first(b, off));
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
	/* If mounting fails, nothing is to be written. nb_open decides. */
	if (NDevReadOnly(dev) || BDEV(dev)->mounting)
		return 0;
	if (blocks_flush(BDEV(dev)->blocks))
		return -1;
	NDevClearDirty(dev);
	return 0;
}

/* The blocks belong to nb_open/nb_close, not to the library. */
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
	return fstat(blocks_fd(BDEV(dev)->blocks), buf);
}

static int bdev_ioctl(struct ntfs_device *dev, unsigned long request,
		      void *argp)
{
	if (blocks_state(BDEV(dev)->blocks) != NB_ALIVE) {
		errno = ENXIO;
		return -1;
	}
	return ioctl(blocks_fd(BDEV(dev)->blocks), request, argp);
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

static void bdev_destroy(struct bdev *b)
{
	blocks_close(b->blocks);
	free(b->gone);
	free(b);
}

/* ------------------------------------------------------------------ */
/* Volume                                                              */

/* How the volume was left the last time. */
#define LEFT_MARKED 1 /* in use: the dirty mark is there */
#define LEFT_TORN 2   /* in the middle of writing one of the records below */

/* The first attribute of this type in a file record. NULL without one, or if it
 * does not lie in the record: this is read before the library checks it. */
static const ATTR_RECORD *find_attr(const char *record, s64 size,
				    ATTR_TYPES type)
{
	s64 at = le16_to_cpu(((const MFT_RECORD *)record)->attrs_offset);

	while (at + (s64)sizeof(ATTR_RECORD) <= size) {
		const ATTR_RECORD *a = (const ATTR_RECORD *)(record + at);

		if (a->type == AT_END || !a->length)
			break;
		if (a->type == type)
			return a;
		at += le32_to_cpu(a->length);
	}
	return NULL;
}

static int is_marked(const char *record, s64 size)
{
	const ATTR_RECORD *a = find_attr(record, size, AT_VOLUME_INFORMATION);
	s64 value;

	if (!a)
		return 0;
	value = (const char *)a - record + le16_to_cpu(a->value_offset);
	return value + (s64)sizeof(VOLUME_INFORMATION) <= size &&
	       (((const VOLUME_INFORMATION *)(record + value))->flags &
		VOLUME_IS_DIRTY);
}

/* How long the copy of the file table is, from its own file record. 0 if that
 * does not say. */
static s64 length_of_copy(char *record, s64 size)
{
	const ATTR_RECORD *a;

	if (ntfs_mst_post_read_fixup((NTFS_RECORD *)record, size) ||
	    !ntfs_is_mft_record(((MFT_RECORD *)record)->magic))
		return 0;
	a = find_attr(record, size, AT_DATA);
	return a && a->non_resident ? sle64_to_cpu(a->data_size) : 0;
}

/*
 * The first file records exist twice, and the library refuses a volume where
 * they differ. That is how a power cut between the two writes leaves it, and
 * the dirty mark itself is such a record. The table is right then, as it is
 * written first. So for the library the copy says the same, while the caller
 * learns that the volume was not closed properly. Nothing is written here.
 * Returns the flags above, or -1 if it could not be found out.
 */
static int how_it_was_left(struct blocks *b)
{
	NTFS_BOOT_SECTOR boot;
	s64 cluster, record, size, table, copy, held, i;
	char *a = NULL, *c = NULL;
	int ret = -1;

	if (blocks_read(b, &boot, sizeof(boot), 0) != sizeof(boot))
		return -1;
	cluster = le16_to_cpu(boot.bpb.bytes_per_sector);
	/* Above 128 it is a negative power of two. */
	cluster *= boot.bpb.sectors_per_cluster > 128
			   ? (s64)1 << ((256 - boot.bpb.sectors_per_cluster) & 31)
			   : boot.bpb.sectors_per_cluster;
	record = boot.clusters_per_mft_record > 0
			 ? boot.clusters_per_mft_record * cluster
			 : (s64)1 << (-boot.clusters_per_mft_record & 31);
	/* Nonsense is for the library to complain about. */
	if (record < 512 || record > 65536 || (record & (record - 1)) ||
	    __builtin_mul_overflow(sle64_to_cpu(boot.mft_lcn), cluster,
				   &table) ||
	    __builtin_mul_overflow(sle64_to_cpu(boot.mftmirr_lcn), cluster,
				   &copy) ||
	    table <= 0 || copy <= 0)
		return 0;
	size = cluster > 4 * record ? cluster : 4 * record;
	if (size > FILE_first_user * record)
		size = FILE_first_user * record;
	/* A sector may have any size here, and only whole records will do. */
	if (size % record)
		return 0;
	a = malloc(size);
	c = malloc(size);
	if (!a || !c || blocks_read(b, a, size, table) != size)
		goto out;
	/* The copy need not fill its cluster. Four records are always there. */
	memcpy(c, a + FILE_MFTMirr * record, record);
	held = length_of_copy(c, record);
	if (held > 0 && held < size)
		size = held < 4 * record ? 4 * record : held - held % record;
	if (blocks_read(b, c, size, copy) != size)
		goto out;
	if (memcmp(a, c, size) && blocks_pretend(b, a, size, copy))
		goto out;
	ret = 0;
	for (i = 0; i < size; i += record) {
		MFT_RECORD *m = (MFT_RECORD *)(a + i);
		u32 used;

		ntfs_mst_post_read_fixup((NTFS_RECORD *)m, record);
		ntfs_mst_post_read_fixup((NTFS_RECORD *)(c + i), record);
		used = le32_to_cpu(m->bytes_in_use);
		if (used > record || memcmp(m, c + i, used))
			ret |= LEFT_TORN;
	}
	if (is_marked(a + FILE_Volume * record, record))
		ret |= LEFT_MARKED;
out:
	free(a);
	free(c);
	return ret;
}

int ntfs_open_secure_strictly(ntfs_volume *vol);

/* The library's own, renamed by build.rs, looks for this file in the root
 * folder, which a power cut may have left half changed. Only changes need it,
 * so everything else can still be read. */
int ntfs_open_secure(ntfs_volume *vol)
{
	return ntfs_open_secure_strictly(vol) && !NVolReadOnly(vol) ? -1 : 0;
}

int nb_open(int fd, int flags, nb_vol **out)
{
	struct ntfs_device *dev = NULL;
	struct bdev *b = NULL;
	nb_vol *v = NULL;
	ntfs_mount_flags mnt = NTFS_MNT_NONE;
	int left;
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
	b->blocks = blocks_open(fd);
	b->gone = malloc(MAX_GONE * sizeof(*b->gone));
	if (!b->blocks || !b->gone) {
		ret = neg_errno();
		goto fail;
	}
	errno = 0;
	left = how_it_was_left(b->blocks);
	if (left < 0) {
		ret = neg_errno();
		goto fail;
	}
	if ((left & LEFT_TORN) && !(flags & (NB_RDONLY | NB_FORCE))) {
		ret = NB_E_UNCLEAN;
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
	b->mounting = 1;
	v->vol = ntfs_device_mount(dev, mnt);
	if (!v->vol) {
		if (errno == EPERM)
			ret = NB_E_HIBERNATED;
		else if (errno == EOPNOTSUPP)
			ret = NB_E_UNCLEAN;
		/* A folder it looks into may be half changed. Reading does not
		 * need that one, so this is no reason to refuse everything. */
		else if (left && !(flags & (NB_RDONLY | NB_FORCE)))
			ret = NB_E_UNCLEAN;
		else
			ret = errno == ENOENT ? -EIO : neg_errno();
		goto fail;
	}
	ntfs_create_lru_caches(v->vol);
	if (ntfs_volume_get_free_space(v->vol)) {
		ret = neg_errno();
		goto fail_mounted;
	}
	if (!(flags & NB_RDONLY) &&
	    (left || (v->vol->flags & VOLUME_IS_DIRTY))) {
		if (!(flags & NB_FORCE)) {
			ret = NB_E_UNCLEAN;
			goto fail_mounted;
		}
		v->keep_dirty = 1;
	}
	/* What the library tidied up on the way in. */
	b->mounting = 0;
	if (blocks_flush(b->blocks)) {
		ret = neg_errno();
		goto fail_mounted;
	}
	b->vol = v->vol;
	*out = v;
	return 0;

fail_mounted:
	blocks_give_up(b->blocks);
	ntfs_umount(v->vol, FALSE);
	dev = NULL; /* released by ntfs_umount */
fail:
	if (dev)
		ntfs_device_free(dev);
	bdev_destroy(b);
	free(v);
	return ret;
}

/* What the library itself still holds back: sizes of its own files. */
static int sync_own_files(ntfs_volume *vol)
{
	ntfs_inode *inodes[] = { vol->lcnbmp_ni, vol->mft_ni,
				 vol->mftmirr_ni, vol->vol_ni };
	size_t i;

	for (i = 0; i < sizeof(inodes) / sizeof(inodes[0]); i++)
		if (inodes[i] && NInoDirty(inodes[i]) &&
		    ntfs_inode_sync(inodes[i]))
			return neg_errno();
	return 0;
}

/* The clusters given up are free from here on. A flush has to follow before
 * the next change. */
static int release(ntfs_volume *vol)
{
	struct bdev *b = BDEV(vol->dev);
	int i, ret = 0;

	b->releasing = 1;
	for (i = 0; i < b->ngone && !ret; i++)
		if (ntfs_bitmap_clear_run(vol->lcnbmp_na, b->gone[i].lcn,
					  b->gone[i].count))
			ret = neg_errno();
	/* All or none, or some could be taken before they are safe. */
	while (ret && i--)
		ntfs_bitmap_set_run(vol->lcnbmp_na, b->gone[i].lcn,
				    b->gone[i].count);
	b->releasing = 0;
	return ret;
}

/* Everything is safe afterwards. Never in the middle of a change: the drive
 * would have half of it for as long as the rest is held. */
static int save(ntfs_volume *vol)
{
	struct bdev *b = BDEV(vol->dev);
	int ret = sync_own_files(vol);

	if (!ret)
		ret = release(vol);
	if (ret)
		return ret;
	/* If this fails the drive is lost, and nothing can be put anywhere. */
	if (vol->dev->d_ops->sync(vol->dev))
		return neg_errno();
	b->ngone = b->gone_full = 0;
	b->gone_clusters = 0;
	vol->full_zones = 0;
	return 0;
}

int nb_close(nb_vol *v)
{
	struct bdev *b;
	int ret = 0;

	if (!v)
		return 0;
	b = BDEV(v->vol->dev);
	errno = 0;
	if (b->ngone)
		ret = save(v->vol);
	b->vol = NULL;
	if (ntfs_umount(v->vol, FALSE) && !ret)
		ret = neg_errno();
	if (blocks_unsaved(b->blocks))
		ret = NB_E_UNSAVED;
	bdev_destroy(b);
	free(v);
	return ret;
}

int nb_state(nb_vol *v)
{
	return blocks_state(BLOCKS(v->vol));
}

#ifdef NB_FAULTS
void nb_forget_cache(nb_vol *v)
{
	blocks_forget(BLOCKS(v->vol));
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

/* Nothing else is held when the mark goes out, as every change is made after
 * it. So the mark is safe before the first of them can reach the device. */
int nb_begin(nb_vol *v)
{
	struct blocks *b = BLOCKS(v->vol);
	int idle = !blocks_unsaved(b);
	int ret = 0;

	errno = 0;
	if (NVolReadOnly(v->vol))
		return -EROFS;
	if (!v->marked && ntfs_volume_write_flags(v->vol, v->vol->flags |
							  VOLUME_IS_DIRTY))
		ret = neg_errno();
	if (!ret)
		ret = save(v->vol);
	if (!ret)
		v->marked = 1;
	else if (idle && blocks_gone(b))
		/* Only the mark is missing, and nobody's change. */
		blocks_give_up(b);
	return ret;
}

int nb_commit(nb_vol *v)
{
	int ret;

	errno = 0;
	ret = save(v->vol);
	if (ret || v->keep_dirty)
		return ret;
	/* All is safe, and only now the mark goes. */
	if (ntfs_volume_write_flags(v->vol, v->vol->flags & ~VOLUME_IS_DIRTY))
		ret = neg_errno();
	else
		ret = save(v->vol);
	if (ret)
		/* Not to be written along with later changes. */
		ntfs_volume_write_flags(v->vol, v->vol->flags | VOLUME_IS_DIRTY);
	else
		v->marked = 0;
	return ret;
}

int nb_write_back(nb_vol *v)
{
	int ret;

	errno = 0;
	if (NVolReadOnly(v->vol))
		return 0;
	ret = sync_own_files(v->vol);
	if (ret)
		return ret;
	return blocks_write_back(BLOCKS(v->vol)) ? neg_errno() : 0;
}

int nb_save(nb_vol *v)
{
	errno = 0;
	return save(v->vol);
}

/* Changes by path come in groups of any length, with nobody else to save in
 * between. So no change is held for longer than this, in seconds. */
#define MAX_HELD 5
/* Kept free for what a change needs besides the contents, in bytes. */
#define SPARE (1024 * 1024)

/*
 * Before every change that takes up to `need` bytes. The volume is in order
 * then, so what has to go to the device soon goes now.
 */
static int before_change(nb_vol *v, s64 need)
{
	struct bdev *b = BDEV(v->vol->dev);
	s64 room = v->vol->free_clusters - b->gone_clusters;
	int ret = 0;

	b->ntaken = 0;
	errno = 0;
	if (blocks_age(b->blocks) >= MAX_HELD || b->gone_full ||
	    b->ngone > MAX_GONE / 2 ||
	    (b->ngone && room < (need + SPARE) >> v->vol->cluster_size_bits))
		ret = save(v->vol);
	else if (blocks_crowded(b->blocks))
		ret = nb_write_back(v);
	b->gone_before = b->gone_clusters;
	return ret;
}

/*
 * Whether to try a change once more. The library puts contents together from a
 * few places at most, so it can run out of room while much was given up. When
 * the change has failed all is undone and closed: the volume is in order, and
 * a save turns that into room. Other changes take single clusters, for which
 * SPARE is enough.
 */
static int found_room(nb_vol *v, int ret)
{
	return ret == -ENOSPC && BDEV(v->vol->dev)->gone_before && !nb_save(v);
}

/* ntfs_attr_pwrite, telling the contents from the rest. */
static s64 write_contents(nb_vol *v, ntfs_attr *na, s64 pos, s64 count,
			  const void *buf)
{
	struct bdev *b = BDEV(v->vol->dev);
	s64 n;

	b->file = na;
	n = ntfs_attr_pwrite(na, pos, count, buf);
	b->file = NULL;
	return n;
}

static int finish_compressed(nb_vol *v, ntfs_attr *na)
{
	struct bdev *b = BDEV(v->vol->dev);
	int ret;

	if (!(na->data_flags & ATTR_COMPRESSION_MASK))
		return 0;
	b->file = na;
	ret = ntfs_attr_pclose(na);
	b->file = NULL;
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
	int ret = before_change(v, 0);

	if (!ret)
		ret = create(v, path, S_IFDIR, &ni, &dir);
	return ret ? ret : close_created(ni, dir);
}

static int write_new(nb_vol *v, const char *path, s64 size_hint, s64 mtime_ms,
		     nb_source_cb cb, void *ctx, int *asked)
{
	ntfs_inode *ni, *dir;
	ntfs_attr *na = NULL;
	char *buf = NULL;
	s64 pos = 0;
	int ret, cret;

	ret = before_change(v, size_hint);
	if (!ret)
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
	*asked = 1;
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
			n = write_contents(v, na, pos + done, got - done,
					   buf + done);
			if (n <= 0) {
				ret = neg_errno();
				goto close;
			}
			done += n;
		}
		pos += got;
		ret = before_change(v, IO_CHUNK);
		if (ret)
			goto close;
	}
	errno = 0;
	if (na->data_size != pos && ntfs_attr_truncate(na, pos))
		ret = neg_errno();
	if (!ret && finish_compressed(v, na))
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

int nb_write_new(nb_vol *v, const char *path, int64_t size_hint,
		 int64_t mtime_ms, nb_source_cb cb, void *ctx)
{
	int asked = 0;
	int ret = write_new(v, path, size_hint, mtime_ms, cb, ctx, &asked);

	/* The source gives everything only once. Before it is asked there is a
	 * place for all of it. */
	if (!asked && found_room(v, ret))
		ret = write_new(v, path, size_hint, mtime_ms, cb, ctx, &asked);
	return ret;
}

int nb_remove(nb_vol *v, const char *path)
{
	ntfs_inode *ni, *dir;
	ntfschar *name;
	int len, ret;

	ret = before_change(v, 0);
	if (ret)
		return ret;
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

	ret = before_change(v, 0);
	if (!ret)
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

static int close_changed(nb_vol *v, ntfs_inode *ni, ntfs_attr *na, int ret)
{
	errno = 0;
	if (finish_compressed(v, na) && !ret)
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

static int write_at(nb_vol *v, uint64_t ref, const void *buf, size_t len,
		    s64 off)
{
	ntfs_inode *ni;
	ntfs_attr *na;
	size_t done = 0;
	int ret = before_change(v, len);

	if (!ret)
		ret = open_data(v, ref, &ni, &na);
	if (ret)
		return ret;
	while (done < len) {
		s64 n;

		errno = 0;
		n = write_contents(v, na, off + done, len - done,
				   (const char *)buf + done);
		if (n <= 0) {
			ret = neg_errno();
			break;
		}
		done += n;
	}
	return close_changed(v, ni, na, ret);
}

int nb_pwrite(nb_vol *v, uint64_t ref, const void *buf, size_t len,
	      int64_t off)
{
	int ret = write_at(v, ref, buf, len, off);

	return found_room(v, ret) ? write_at(v, ref, buf, len, off) : ret;
}

int nb_truncate(nb_vol *v, uint64_t ref, int64_t size)
{
	ntfs_inode *ni;
	ntfs_attr *na;
	int ret = before_change(v, size);

	if (!ret)
		ret = open_data(v, ref, &ni, &na);
	if (ret)
		return ret;
	errno = 0;
	if (na->data_size != size && ntfs_attr_truncate(na, size))
		ret = neg_errno();
	return close_changed(v, ni, na, ret);
}

/* Times are in NTFS units; zero leaves one as it is. */
int nb_set_times(nb_vol *v, uint64_t ref, int64_t modified, int64_t accessed)
{
	ntfs_inode *ni;
	u64 times[3];
	int ret = before_change(v, 0);

	if (ret)
		return ret;
	ni = open_ref(v, ref);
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
	int ret = before_change(v, 0);

	if (!ret)
		ret = to_name(v, mb, TRUE, &name, &len);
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
	int ret = before_change(v, 0);

	if (ret)
		return ret;
	if (to_name(v, mb, FALSE, &name, &len))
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
	int ret = before_change(v, 0);

	if (!ret)
		ret = nb_child(v, from_dir, from, &ref);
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
