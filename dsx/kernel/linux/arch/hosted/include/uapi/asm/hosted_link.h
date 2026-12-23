/* SPDX-License-Identifier: (GPL-2.0-only WITH Linux-syscall-note) OR Apache-2.0 */
/*
 * Connections to programs of the host, for a program of the guest.
 *
 * Each such program has a device, /dev/host-<name>, so who may reach it is decided as for any
 * file. A program opens the device and asks it for a connection. What it gets is the file of a
 * connected stream socket, closed on exec, that does what a stream socket does: send, recv,
 * poll, shutdown and the time limits of SOL_SOCKET.
 *
 * The device itself can be polled: POLLIN while the host takes its program as listening. Once
 * the program went away after the device was opened (a connection it ended or did not take, or
 * it started again), that file says POLLHUP from then on, as a terminal that was hung up does.
 * Who waits for the program to come back opens the device again and waits for POLLIN, which
 * comes when the program says it listens again: nobody needs to try on a timer.
 *
 * Where the program of the host takes memory (one inside the kernel's own process, or one the
 * host names as taking it), the connection also has memory that both sides map, for what is too
 * large to send: the program of the guest maps the socket once, from offset 0, shared, for
 * reading and writing, as long as it wants it to be, up to HOSTED_LINK_SHARED_MOST bytes. It
 * reads as zeros at first, and costs memory only where it is written. What goes there and how
 * the two sides tell each other about it is theirs to agree on. A program in another process
 * hears of the memory before anything else on the connection, so the socket is mapped before
 * anything goes either way on it. ENODEV: the program of the host takes no memory; EBUSY: the
 * socket has its memory already, or has sent or heard something. The memory stays as long as
 * the mapping does, also after the socket is closed. The program of the host keeps what it was
 * given for as long as it wants; the memory is never the guest's again once both sides let go
 * of it.
 */
#ifndef _UAPI_ASM_HOSTED_LINK_H
#define _UAPI_ASM_HOSTED_LINK_H

#include <linux/ioctl.h>

/* Returns the file. ECONNREFUSED: the host's program does not answer now. */
#define HOSTED_LINK_CONNECT	_IO('H', 0xd0)

/* The most memory a connection shares with the host. */
#define HOSTED_LINK_SHARED_MOST	(256UL << 20)

#endif
