/* The drive behind the library: small writes are held in memory and joined,
 * sequential reads look ahead. SPDX: GPL-2.0-or-later */
#ifndef NTFS_BRIDGE_BLOCKS_H
#define NTFS_BRIDGE_BLOCKS_H

#include "types.h"

struct blocks;

/* Takes ownership of fd, also on failure (NULL and errno). */
struct blocks *blocks_open(int fd);
/* What is still held is gone afterwards. Flush first. */
void blocks_close(struct blocks *b);

/* Both return the bytes done, which are fewer than asked at the end of the
 * device or where it cannot be read, or -1 and errno. */
s64 blocks_read(struct blocks *b, void *buf, s64 count, s64 off);
/* early: goes to the device before all that is not, which may point to it. */
s64 blocks_write(struct blocks *b, const void *buf, s64 count, s64 off,
		 int early);

/* Hands everything held to the device, what is early first. The device may
 * still keep it in a cache of its own. */
int blocks_write_back(struct blocks *b);
/* The same, and empties that cache, also in between. When this returns 0 all
 * is safe. */
int blocks_flush(struct blocks *b);
/* Forgets what is held and leaves the device alone from now on. */
void blocks_give_up(struct blocks *b);

/* Reads of this place return buf from now on. Not written to the device. */
int blocks_pretend(struct blocks *b, const void *buf, s64 count, s64 off);

/* NB_ALIVE and so on. */
int blocks_state(const struct blocks *b);
/* Lost because it is not there any more, and not because it refused. */
int blocks_gone(const struct blocks *b);
/* Something was written since the last completed flush. */
int blocks_unsaved(const struct blocks *b);
/* For how many seconds. */
int blocks_age(const struct blocks *b);
/* A write-back should come soon. Without one some of what is held may have to
 * go out in the middle of a change, when it makes no sense yet. */
int blocks_crowded(const struct blocks *b);
int blocks_fd(const struct blocks *b);

#ifdef NB_FAULTS
void blocks_forget(struct blocks *b);
#endif

#endif
