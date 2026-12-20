/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _HOSTED_NET_LINK_H
#define _HOSTED_NET_LINK_H

/*
 * What a stream socket does whose bytes wait with the host (link.c). `link` is the host's number
 * for the connection.
 */

#include <linux/net.h>
#include <net/sock.h>

#include <asm/host.h>

/*
 * The socket hears of the connection from here on, until hosted_link_leave(). What the host says of an
 * end that was no good one is the socket's error then.
 */
int hosted_link_join(struct sock *sk, unsigned long link);
void hosted_link_leave(unsigned long link);

/*
 * The TCP socket with the next link after `*link`, which becomes it, or NULL. The caller lets go
 * of the socket with sock_put().
 */
struct sock *hosted_link_after(unsigned long *link);

/* What state TCP would have a connection of the host's in, or 0 for a socket that has none. */
int hosted_connection_state(struct sock *sk);

int hosted_link_send(struct sock *sk, unsigned long link, struct msghdr *msg);
int hosted_link_receive(struct sock *sk, unsigned long link, struct msghdr *msg, size_t size,
			int flags);
__poll_t hosted_link_poll(struct sock *sk, unsigned long link);

/*
 * Sleeps until the connection is in one of `states` or this side was shut down in one of the
 * ways `shut`. Called with the socket locked, which is let go meanwhile. An error when
 * `*timeo` is over or a signal came.
 */
int hosted_link_wait(struct sock *sk, unsigned long link, long *timeo, unsigned long states,
		     int shut);

/*
 * The address `uaddr` as the host has it, when it is for the host to reach: neither one of the
 * guest's own, nor one it has a route to or forbids, nor one that the kernel has something to say
 * about first (socket.c).
 */
bool hosted_leaves(struct sock *sk, struct sockaddr *uaddr, int length,
		   struct hosted_address *to);

/*
 * The address the socket is bound to, as the host is to have it. Whether others than the guest's
 * programs are to reach it there: it is bound, and not to 127.0.0.1 or the like.
 */
bool hosted_is_for_others(struct sock *sk, struct hosted_address *at);

/* How many ports the kernel chooses before it is said that none is free with the host too. */
#define HOSTED_PORTS_TRIED	32

/* What bind() noted is as before, for a socket that has no port of the kernel's any more. */
void hosted_unbind(struct sock *sk);

/* The other side's address, and this side's as the host has it, are the socket's from here on. */
void hosted_note_peer(struct sock *sk, const struct hosted_address *to);
void hosted_note_here(struct sock *sk, unsigned long link);

/* The address the socket is connected to. */
void hosted_peer(struct sock *sk, struct hosted_address *to);

/* Something came for a UDP socket. Called in an interrupt (datagram.c). */
void hosted_datagrams_came(struct sock *sk);

/* Something came for a ping socket. Called in an interrupt (echo.c). */
void hosted_echoes_came(struct sock *sk);

/*
 * A datagram of `length` bytes from `from` comes to the UDP socket, as if a device had brought
 * it. Called with interrupts' bottom halves off.
 */
void hosted_datagram_put(struct sock *sk, const struct hosted_address *from, const void *bytes,
			 int length);

/*
 * Connections that programs of the host made to sockets of the guest (reach.c): the new ones,
 * and news of connection `link`, whether it is one of them. Called in an interrupt.
 */
#if IS_BUILTIN(CONFIG_UNIX)
void hosted_reach_interrupt(void);
bool hosted_reach_came(unsigned long link);
#else
static inline void hosted_reach_interrupt(void)
{
}

static inline bool hosted_reach_came(unsigned long link)
{
	return false;
}
#endif

/* The socket's error, negative, and none from then on. */
int hosted_link_error(struct sock *sk, unsigned long link);

/*
 * The kernel's own connections to the host's programs, for what the kernel serves the guest's
 * programs itself (graphics_memory.c).
 *
 * hosted_link_connect makes a socket to the host's program `name`, once the program answered;
 * kernel_sendmsg(), kernel_recvmsg() and sock_release() use it as any socket. hosted_link_share
 * makes `count` pieces of HOSTED_SHARE_PIECE bytes and has the host give them to that program,
 * as a mapping of a program's socket does (link_mmap); once per socket. The memory has a user for
 * the host and one for the caller, who lets go of it with hosted_link_unshare(), and is free once
 * both have: each piece is new memory of the kernel's then, while the program keeps what it took.
 * hosted_link_piece is the first of the piece's pages, which are each held on their own.
 */
struct link_shared;
int hosted_link_connect(const char *name, struct socket **made);
/* Whether the host's program `name` is there to connect to, as far as the host knows. */
bool hosted_link_present(const char *name);
struct link_shared *hosted_link_share(struct socket *sock, unsigned long count);
struct page *hosted_link_piece(struct link_shared *shared, unsigned long index);
void hosted_link_unshare(struct link_shared *shared);
/*
 * Has the host commit the piece that holds `page`, a page of shared memory, if it has not: the
 * host backs a piece only once it is first touched, and the kernel says so before it touches one
 * itself. 0, or -ENOMEM when the host has no memory for it.
 */
int hosted_link_ready(struct page *page);

/* The program of the host that backs the guest's graphics memory: the renderer. */
#define HOSTED_GRAPHICS_MEMORY_LINK	"graphics-memory"

#endif
