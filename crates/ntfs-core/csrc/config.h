/* Hand-written replacement for the autoconf output of ntfs-3g.
 * Only macOS and Linux are targeted: Windows uses its own NTFS driver. */
#ifndef NTFS_BRIDGE_CONFIG_H
#define NTFS_BRIDGE_CONFIG_H

#define PACKAGE "ntfs-3g"
#define VERSION "2026.12.17"
#define DISABLE_PLUGINS 1
#define NO_NTFS_DEVICE_DEFAULT_IO_OPS 1
#define WORDS_LITTLEENDIAN 1

#define HAVE_CLOCK_GETTIME 1
#define HAVE_CTYPE_H 1
#define HAVE_ERRNO_H 1
#define HAVE_FCNTL_H 1
#define HAVE_FFS 1
#define HAVE_GETTIMEOFDAY 1
#define HAVE_INTTYPES_H 1
#define HAVE_LIMITS_H 1
#define HAVE_LOCALE_H 1
#define HAVE_MBSINIT 1
#define HAVE_REALPATH 1
#define HAVE_STDARG_H 1
#define HAVE_STDDEF_H 1
#define HAVE_STDINT_H 1
#define HAVE_STDIO_H 1
#define HAVE_STDLIB_H 1
#define HAVE_STRING_H 1
#define HAVE_STRSEP 1
#define HAVE_SYSLOG_H 1
#define HAVE_SYS_IOCTL_H 1
#define HAVE_SYS_MOUNT_H 1
#define HAVE_SYS_PARAM_H 1
#define HAVE_SYS_STAT_H 1
#define HAVE_SYS_TYPES_H 1
#define HAVE_TIME_H 1
#define HAVE_UNISTD_H 1
#define HAVE_WCHAR_H 1

#ifdef __APPLE__
#define HAVE_SYS_DISK_H 1
#define HAVE_MACHINE_ENDIAN_H 1
#else
#define HAVE_BYTESWAP_H 1
#define HAVE_ENDIAN_H 1
#define HAVE_LINUX_FD_H 1
#define HAVE_LINUX_FS_H 1
#define HAVE_LINUX_HDREG_H 1
#define HAVE_SYS_SYSMACROS_H 1
#define MAJOR_IN_SYSMACROS 1
#endif

#endif
