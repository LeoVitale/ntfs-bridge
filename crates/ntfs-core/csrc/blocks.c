/* See blocks.h. SPDX: GPL-2.0-or-later */
#include "config.h"

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#ifdef __APPLE__
#include <sys/disk.h>
#else
#include <linux/fs.h>
#endif

#include "blocks.h"
#include "bridge.h"

/*
 * The library writes a file record, an index block and a bitmap for every
 * small change, over and over at the same places, and raw devices have no
 * system cache. So everything passes through lines of this size.
 */
#define LINE 16384
/*
 * New files are placed at regular distances, which would all fall on the same
 * line of a simple table. Hence small sets, found by a hash.
 */
#define WAYS 8
#define SETS 448
#define LINES (WAYS * SETS) /* 56 MB */
/* Largest access to the device, and how far reading looks ahead. */
#define JOIN (1024 * 1024)
/* So much of what goes first is held at most, in bytes: contents of files,
 * most of the time. */
#define MAX_EARLY (8 * 1024 * 1024)
#define MEM_ALIGN 4096
/* Many drives rewrite this much for any smaller write. */
#define BLOCK 4096
#define MAX_BAD 8

/*
 * A drive whose controller has hung refuses everything until it loses power.
 * Asking on and on does not help it, so after this many refusals we stop.
 * Reads do not count: one bad spot must not hide the other files.
 */
#define MAX_FAILED_WRITES 3

/* One bit per sector of a line. The upper half stays zero. */
typedef uint64_t mask;

struct line {
	s64 no; /* place on the device in lines, plus one; 0 if unused */
	uint64_t used; /* larger is more recent */
	mask valid;
	mask held;     /* not on the device yet */
	mask early;    /* those of the held ones to be written first */
	char *data;
};

struct blocks {
	int fd;
	s64 sector;
	s64 size; /* in whole sectors, 0 if unknown */
	char *memory;
	struct line *lines;
	struct line **order;
	char *in, *out; /* JOIN bytes each */
	uint64_t clock;
	s64 held_early; /* sectors */
	int crowded;    /* little room for more of the others */

	s64 next_read; /* where a sequential read would go on */
	s64 rough;     /* looking ahead failed from here, -JOIN if it did not */
	s64 bad[MAX_BAD]; /* lines that cannot be read as a whole, plus one */
	int next_bad;

	int lost;    /* gone, or given up on. Nothing reaches it any more. */
	int gone;    /* that is why */
	int unsaved; /* writes since the last completed flush */
	int early;   /* early ones have reached the device since then */
	time_t since; /* the first of those */
	int failed_writes; /* in a row */
#ifdef NB_FAULTS
	nb_gate_cb gate;
	void *gate_ctx;
#endif
};

/* Does not jump when somebody sets the clock. */
static time_t now(void)
{
	struct timespec t = { 0 };

	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec;
}

/* ------------------------------------------------------------------ */
/* The device                                                          */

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
static int may_access(struct blocks *b, int what, const void *buf, s64 count,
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

/* Once lost, it is we who refuse, with the same error. */
static void note_error(struct blocks *b)
{
	if (!b->lost && (errno == ENXIO || errno == ENODEV))
		b->lost = b->gone = 1;
}

/* All of it or -1. */
static int device_read(struct blocks *b, char *buf, s64 count, s64 off)
{
	s64 done = 0;

	if (!may_access(b, NB_READ, NULL, count, off)) {
		note_error(b);
		return -1;
	}
	while (done < count) {
		ssize_t n = pread(b->fd, buf + done, count - done, off + done);

		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0) {
			if (!n)
				errno = EIO;
			note_error(b);
			return -1;
		}
		done += n;
	}
	return 0;
}

static int device_write_once(struct blocks *b, const char *buf, s64 count,
			     s64 off)
{
	s64 done = 0;

	if (!may_access(b, NB_WRITE, buf, count, off))
		return -1;
	while (done < count) {
		ssize_t n = pwrite(b->fd, buf + done, count - done, off + done);

		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0) {
			if (!n)
				errno = EIO;
			return -1;
		}
		done += n;
	}
	return 0;
}

/*
 * What is written here was accepted long ago, so there is nobody left to do it
 * again. It works within a few tries or the drive is lost.
 */
static int device_write(struct blocks *b, const char *buf, s64 count, s64 off)
{
	while (device_write_once(b, buf, count, off)) {
		note_error(b);
		if (++b->failed_writes >= MAX_FAILED_WRITES)
			b->lost = 1;
		if (b->lost)
			return -1;
	}
	b->failed_writes = 0;
	return 0;
}

/*
 * A drive that refuses to empty its cache may have lost any write it had
 * accepted, and a later success would only hide that. So it gets no second
 * chance.
 */
static int device_flush(struct blocks *b)
{
	int ret = -1;

	if (may_access(b, NB_FLUSH, NULL, 0, 0)) {
#ifdef __APPLE__
		ret = ioctl(b->fd, DKIOCSYNCHRONIZECACHE);
		if (ret && errno == ENOTTY)
			ret = fcntl(b->fd, F_FULLFSYNC);
#else
		ret = fsync(b->fd);
#endif
	}
#ifdef __APPLE__
	/* Some USB bridges have no cache to flush and say so. */
	if (ret && (errno == ENOTSUP || errno == ENOTTY || errno == EINVAL))
		ret = 0;
#endif
	if (ret) {
		note_error(b);
		b->lost = 1;
	}
	return ret ? -1 : 0;
}

/* ------------------------------------------------------------------ */
/* Lines                                                               */

static mask sectors(int first, int count)
{
	return (((mask)1 << count) - 1) << first;
}

/* The sectors that hold count bytes from skip on. */
static mask covering(const struct blocks *b, s64 skip, s64 count)
{
	int first = skip / b->sector;
	int last = (skip + count - 1) / b->sector;

	return sectors(first, last - first + 1);
}

/* Takes the first run of sectors out of m. */
static int next_run(mask *m, int *first)
{
	int count;

	if (!*m)
		return 0;
	*first = __builtin_ctzll(*m);
	count = __builtin_ctzll(~(*m >> *first));
	*m &= ~sectors(*first, count);
	return count;
}

static struct line *set_of(struct blocks *b, s64 no)
{
	uint64_t h = (uint64_t)no * 0x9E3779B97F4A7C15ull;

	return b->lines + (h >> 32) % SETS * WAYS;
}

static struct line *find(struct blocks *b, s64 no)
{
	struct line *set = set_of(b, no);
	int i;

	for (i = 0; i < WAYS; i++)
		if (set[i].no == no + 1)
			return &set[i];
	return NULL;
}

/* The one used longest ago of those that hold nothing back. */
static struct line *oldest(struct line *set)
{
	struct line *best = NULL;
	int i;

	for (i = 0; i < WAYS; i++)
		if (!set[i].held && (!best || set[i].used < best->used))
			best = &set[i];
	return best;
}

static int write_held(struct blocks *b, int early);

/* The line for this place, empty if it was not there. Unless it has to be, it
 * is not made room for by writing: then NULL is no error. */
static struct line *take(struct blocks *b, s64 no, int has_to)
{
	struct line *l = find(b, no);

	if (!l) {
		struct line *set = set_of(b, no);

		l = oldest(set);
		if (!l && !has_to)
			return NULL;
		if (!l) {
			if (write_held(b, 1))
				return NULL;
			l = oldest(set);
		}
		if (!l) {
			if (write_held(b, 0))
				return NULL;
			l = oldest(set);
		}
		l->no = no + 1;
		l->valid = l->held = l->early = 0;
	}
	l->used = ++b->clock;
	return l;
}

/* ------------------------------------------------------------------ */
/* Writing back                                                        */

static int by_place(const void *x, const void *y)
{
	const struct line *a = *(struct line *const *)x;
	const struct line *b = *(struct line *const *)y;

	return a->no < b->no ? -1 : a->no > b->no;
}

/*
 * Adds the neighbours needed to write whole blocks, which spares the drive
 * from reading them first. Not if one is held back itself: its turn may come
 * later, and the order matters.
 */
static mask whole_blocks(const struct blocks *b, const struct line *l, mask m)
{
	int n = BLOCK / b->sector;
	int i;

	for (i = 0; n > 1 && i < LINE / b->sector; i += n) {
		mask block = sectors(i, n);

		if ((m & block) && !(block & ~l->valid) &&
		    !(block & l->held & ~m))
			m |= block;
	}
	return m;
}

/* The first len bytes of `out` go to the device and are held no longer. */
static int put(struct blocks *b, s64 off, s64 len)
{
	s64 at = off;

	if (device_write(b, b->out, len, off))
		return -1;
	while (at < off + len) {
		s64 skip = at % LINE;
		s64 n = LINE - skip < off + len - at ? LINE - skip
						     : off + len - at;
		struct line *l = find(b, at / LINE);
		mask m = covering(b, skip, n);

		b->held_early -=
			__builtin_popcountll(l->held & l->early & m);
		l->held &= ~m;
		l->early &= ~m;
		at += n;
	}
	return 0;
}

/* One kind of what is held, in the order of the device, neighbours joined. */
static int write_held(struct blocks *b, int early)
{
	s64 start = 0, len = 0;
	int n = 0, i;

	for (i = 0; i < LINES; i++) {
		struct line *l = &b->lines[i];

		if (l->held & (early ? l->early : ~l->early))
			b->order[n++] = l;
	}
	qsort(b->order, n, sizeof(*b->order), by_place);
	for (i = 0; i < n; i++) {
		struct line *l = b->order[i];
		mask m = l->held & (early ? l->early : ~l->early);
		int first, count;

		m = whole_blocks(b, l, m);
		while ((count = next_run(&m, &first))) {
			s64 at = (l->no - 1) * LINE + first * b->sector;
			s64 left = count * b->sector;
			const char *from = l->data + first * b->sector;

			while (left) {
				s64 k = left;

				if (len && (start + len != at || len == JOIN)) {
					if (put(b, start, len))
						return -1;
					len = 0;
				}
				if (!len)
					start = at;
				if (k > JOIN - len)
					k = JOIN - len;
				memcpy(b->out + len, from, k);
				len += k;
				at += k;
				from += k;
				left -= k;
			}
		}
	}
	if (len && put(b, start, len))
		return -1;
	if (early)
		b->early |= n > 0;
	else
		b->crowded = 0;
	return 0;
}

static int holds_others(const struct blocks *b)
{
	int i;

	for (i = 0; i < LINES; i++)
		if (b->lines[i].held & ~b->lines[i].early)
			return 1;
	return 0;
}

int blocks_write_back(struct blocks *b)
{
	if (b->lost) {
		errno = ENXIO;
		return -1;
	}
	return write_held(b, 1) || write_held(b, 0) ? -1 : 0;
}

int blocks_flush(struct blocks *b)
{
	if (b->lost) {
		errno = ENXIO;
		return -1;
	}
	if (!b->unsaved)
		return 0;
	/* The device has an order of its own, so what goes first is made safe
	 * before anything points to it. */
	if (write_held(b, 1) || (b->early && holds_others(b) && device_flush(b)) ||
	    write_held(b, 0) || device_flush(b))
		return -1;
	b->unsaved = b->early = 0;
	return 0;
}

void blocks_give_up(struct blocks *b)
{
	b->lost = 1;
	b->unsaved = 0;
}

/* ------------------------------------------------------------------ */
/* Reading                                                             */

/* What is held is newer than what the device has. */
static void fill(struct blocks *b, struct line *l, const char *from, mask m)
{
	int first, count;

	m &= ~l->valid;
	l->valid |= m;
	while ((count = next_run(&m, &first)))
		memcpy(l->data + first * b->sector, from + first * b->sector,
		       count * b->sector);
}

static int is_bad(const struct blocks *b, s64 no)
{
	int i;

	for (i = 0; i < MAX_BAD; i++)
		if (b->bad[i] == no + 1)
			return 1;
	return 0;
}

/*
 * Brings the needed sectors of one line into memory, and in the same access
 * what follows it up to `end`. If that fails, a bad spot somewhere in there is
 * no reason to refuse the needed ones, so they are read alone. Reading a bad
 * spot can take a drive many seconds: it is not tried in vain again.
 */
static struct line *load(struct blocks *b, s64 no, mask need, s64 end,
			 int *alone)
{
	s64 from = no * LINE;
	s64 to = (end + LINE - 1) / LINE * LINE;
	struct line *l;
	int first, count;
	s64 k;

	if (to > from + JOIN)
		to = from + JOIN;
	for (k = no; k < to / LINE; k++)
		if (is_bad(b, k))
			to = k * LINE;
	if (b->size && to > b->size)
		to = b->size;
	if (!*alone && to > from) {
		if (!device_read(b, b->in, to - from, from)) {
			/* The needed one last, or another could take its place. */
			for (k = (to - 1) / LINE; k > no; k--) {
				s64 at = k * LINE;
				s64 n = to - at < LINE ? to - at : LINE;

				l = take(b, k, 0);
				if (l)
					fill(b, l, b->in + (at - from),
					     covering(b, 0, n));
			}
			l = take(b, no, 1);
			if (l)
				fill(b, l, b->in,
				     covering(b, 0, to - from < LINE ? to - from
								     : LINE));
			return l;
		}
		*alone = 1;
		b->rough = from;
	}
	l = b->lost ? NULL : take(b, no, 1);
	if (!l)
		return NULL;
	need &= ~l->valid;
	while ((count = next_run(&need, &first))) {
		s64 at = first * b->sector;

		if (device_read(b, b->in + at, count * b->sector, from + at)) {
			int err = errno;

			if (!is_bad(b, no)) {
				b->bad[b->next_bad] = no + 1;
				b->next_bad = (b->next_bad + 1) % MAX_BAD;
			}
			errno = err;
			return NULL;
		}
		fill(b, l, b->in, sectors(first, count));
	}
	return l;
}

s64 blocks_read(struct blocks *b, void *buf, s64 count, s64 off)
{
	s64 done = 0, end;
	int alone = 0;

	if (count < 0 || off < 0) {
		errno = EINVAL;
		return -1;
	}
	if (b->lost) {
		errno = ENXIO;
		return -1;
	}
	if (b->size && count > b->size - off)
		count = off < b->size ? b->size - off : 0;
	end = off + count;
	/* Records and indexes come in between, and are small. */
	if (count > BLOCK) {
		int calm = off < b->rough || off >= b->rough + JOIN;

		if (off == b->next_read && calm)
			end = off + JOIN;
		b->next_read = off + count;
	}
	while (done < count) {
		s64 no = (off + done) / LINE;
		s64 skip = (off + done) % LINE;
		s64 n = LINE - skip < count - done ? LINE - skip : count - done;
		mask need = covering(b, skip, n);
		struct line *l = find(b, no);

		if (!l || (need & ~l->valid)) {
			l = load(b, no, need, end, &alone);
			if (!l)
				return done ? done : -1;
		}
		l->used = ++b->clock;
		memcpy((char *)buf + done, l->data + skip, n);
		done += n;
	}
	return done;
}

int blocks_pretend(struct blocks *b, const void *buf, s64 count, s64 off)
{
	s64 done = 0;

	while (done < count) {
		s64 skip = (off + done) % LINE;
		s64 n = LINE - skip < count - done ? LINE - skip : count - done;
		mask m = covering(b, skip, n);
		struct line *l = take(b, (off + done) / LINE, 1);

		if (!l)
			return -1;
		memcpy(l->data + skip, (const char *)buf + done, n);
		l->valid |= m;
		done += n;
	}
	return 0;
}

/* ------------------------------------------------------------------ */
/* Writing                                                             */

/* Lines of a set run out when all hold something back. That is seen coming. */
static void look_around(struct blocks *b, const struct line *l)
{
	const struct line *set = b->lines + (l - b->lines) / WAYS * WAYS;
	int i, n = 0;

	for (i = 0; i < WAYS; i++)
		n += (set[i].held & ~set[i].early) != 0;
	if (n > WAYS / 2)
		b->crowded = 1;
}

s64 blocks_write(struct blocks *b, const void *buf, s64 count, s64 off,
		 int early)
{
	s64 done = 0;
	int alone = 0;

	if (count < 0 || off < 0) {
		errno = EINVAL;
		return -1;
	}
	if (b->lost) {
		errno = ENXIO;
		return -1;
	}
	/* Found out now and not when nobody is listening any more. */
	if (b->size && (off > b->size || count > b->size - off)) {
		errno = EIO;
		return -1;
	}
	while (done < count) {
		s64 no = (off + done) / LINE;
		s64 skip = (off + done) % LINE;
		s64 n = LINE - skip < count - done ? LINE - skip : count - done;
		mask m = covering(b, skip, n);
		mask need = 0;
		struct line *l = find(b, no);

		/* keep the neighbours of a partly written sector */
		if (skip % b->sector)
			need |= covering(b, skip, 1);
		if ((skip + n) % b->sector)
			need |= covering(b, skip + n - 1, 1);
		if (need && (!l || (need & ~l->valid)))
			l = load(b, no, need, (no + 1) * LINE, &alone);
		else
			l = take(b, no, 1);
		if (!l)
			return done ? done : -1;
		if (!b->unsaved) {
			b->unsaved = 1;
			b->since = now();
		}
		memcpy(l->data + skip, (const char *)buf + done, n);
		l->valid |= m;
		l->held |= m;
		/* Until it is written it stays what it was. */
		if (early) {
			b->held_early += __builtin_popcountll(m & ~l->early);
			l->early |= m;
		} else
			look_around(b, l);
		done += n;
	}
	if (b->held_early * b->sector >= MAX_EARLY && write_held(b, 1))
		return -1;
	return done;
}

/* ------------------------------------------------------------------ */

static void measure(struct blocks *b)
{
	struct stat st;

	b->sector = 4096;
	if (!fstat(b->fd, &st) && S_ISREG(st.st_mode)) {
		b->sector = 512;
		b->size = st.st_size;
	}
#ifdef __APPLE__
	else {
		uint32_t sector = 0;
		uint64_t count = 0;

		if (!ioctl(b->fd, DKIOCGETBLOCKSIZE, &sector) && sector)
			b->sector = sector;
		if (!ioctl(b->fd, DKIOCGETBLOCKCOUNT, &count))
			b->size = count * b->sector;
	}
#else
	else {
		int sector = 0;
		uint64_t size = 0;

		if (!ioctl(b->fd, BLKSSZGET, &sector) && sector > 0)
			b->sector = sector;
		if (!ioctl(b->fd, BLKGETSIZE64, &size))
			b->size = size;
	}
#endif
#ifdef NB_FAULTS
	b->gate = next_gate;
	b->gate_ctx = next_gate_ctx;
	if (next_sector)
		b->sector = next_sector;
#endif
	b->size -= b->size % b->sector;
}

static void *aligned(size_t size)
{
	void *p = NULL;

	return posix_memalign(&p, MEM_ALIGN, size) ? NULL : p;
}

struct blocks *blocks_open(int fd)
{
	struct blocks *b = calloc(1, sizeof(*b));
	int i;

	if (!b) {
		close(fd);
		errno = ENOMEM;
		return NULL;
	}
	b->fd = fd;
	b->next_read = -1;
	b->rough = -JOIN;
	measure(b);
	/* 512 and 4096 are the ones that exist. */
	if (b->sector < 512 || b->sector > LINE ||
	    (b->sector & (b->sector - 1))) {
		blocks_close(b);
		errno = ENOTSUP;
		return NULL;
	}
	/* large and untouched: takes memory only as it fills up */
	b->memory = aligned((size_t)LINES * LINE);
	b->lines = calloc(LINES, sizeof(*b->lines));
	b->order = calloc(LINES, sizeof(*b->order));
	b->in = aligned(JOIN);
	b->out = aligned(JOIN);
	if (!b->memory || !b->lines || !b->order || !b->in || !b->out) {
		blocks_close(b);
		errno = ENOMEM;
		return NULL;
	}
	for (i = 0; i < LINES; i++)
		b->lines[i].data = b->memory + (size_t)i * LINE;
	return b;
}

void blocks_close(struct blocks *b)
{
	if (!b)
		return;
	close(b->fd);
	free(b->memory);
	free(b->lines);
	free(b->order);
	free(b->in);
	free(b->out);
	free(b);
}

int blocks_state(const struct blocks *b)
{
	return !b->lost ? NB_ALIVE : b->unsaved ? NB_UNSAVED : NB_GONE;
}

int blocks_gone(const struct blocks *b)
{
	return b->gone;
}

int blocks_unsaved(const struct blocks *b)
{
	return b->unsaved;
}

int blocks_age(const struct blocks *b)
{
	return b->unsaved ? (int)(now() - b->since) : 0;
}

int blocks_crowded(const struct blocks *b)
{
	return b->crowded;
}

int blocks_fd(const struct blocks *b)
{
	return b->fd;
}

#ifdef NB_FAULTS
void blocks_forget(struct blocks *b)
{
	int i;

	for (i = 0; i < LINES; i++)
		b->lines[i].valid = b->lines[i].held;
	memset(b->bad, 0, sizeof(b->bad));
	b->rough = -JOIN;
}
#endif
