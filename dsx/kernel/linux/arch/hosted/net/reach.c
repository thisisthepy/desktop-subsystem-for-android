// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * Connections that programs of the host make to Unix sockets of the guest (asm/host_table.h,
 * reach_came).
 *
 * The host takes such a connection, and the kernel connects it to the guest's socket at the path
 * the host gives, as a program of the guest would: with the kernel's own credentials, so the
 * guest's program sees root at the other end, and with the kernel's own label to the security
 * policy, which says whom the kernel may connect to. The bytes are copied once each way, between
 * the memory the host keeps for the connection and the guest's socket: nothing keeps them on the
 * way, and no thread waits for them.
 *
 * A connection's work runs when the host says something of it, and when the guest's socket has
 * something to read, has room again or ended. A socket that keeps its messages apart (a
 * sequenced-packet socket) has each message go behind its length in four bytes, lowest byte
 * first, both ways.
 *
 * What waits for the host has a fixed size: the room the host keeps for the connection, and the
 * guest's socket's own buffer. A connection that drops (reach_drops) never holds the guest's
 * program back past that: once the guest's program cannot send any more, the oldest messages that
 * wait go until it may again, and the host is given their number, behind a length whose top bit is
 * set, before the next message. A program that sends faster than its reader takes loses messages,
 * not its own pace, and the reader learns how many.
 */

#include <linux/mm.h>
#include <linux/net.h>
#include <linux/slab.h>
#include <linux/socket.h>
#include <linux/un.h>
#include <linux/unaligned.h>
#include <linux/workqueue.h>
#include <linux/xarray.h>
#include <net/af_unix.h>
#include <net/net_namespace.h>
#include <net/sock.h>

#include <asm/host.h>

#include "link.h"

/* What a message's length takes before it. */
#define HEAD		4
/* The longest message that goes to the guest's socket. */
#define MESSAGE_MOST	(256 << 10)
/* The bit of a length that says it counts the messages dropped there instead. */
#define DROPPED		(1U << 31)

struct reach {
	struct work_struct work;
	unsigned long link;	/* the host's number for the connection */
	unsigned long place;	/* the guest's socket's, as reach_path counts */
	struct socket *sock;	/* once it is connected */
	bool messages;		/* the guest's socket keeps its messages apart */
	bool drops;		/* rather than hold the guest's program back */
	bool shedding;		/* the guest's program was held back, and is not yet free again */
	unsigned long dropped;	/* messages dropped that the host has not been told of */
	bool over;
	/* A message from the host, as it comes: its length, then the message. */
	u8 head[HEAD];
	size_t got;		/* of both */
	u8 *message;		/* only for one that does not lie together where it waits */
	/* A message for the host that did not fit where the host has room together. */
	u8 *out;
	size_t out_length, out_put;
	/* What the socket did before it was the host's. */
	void (*data_ready)(struct sock *sk);
	void (*write_space)(struct sock *sk);
	void (*state_change)(struct sock *sk);
};

/* The connections by the host's numbers. The interrupt holds its lock while it looks at one. */
static DEFINE_XARRAY_FLAGS(reaches, XA_FLAGS_LOCK_IRQ);

/* The guest's socket did something: the work looks at the connection again. */
static void reach_heard(struct sock *sk)
{
	struct reach *it;

	read_lock_bh(&sk->sk_callback_lock);
	it = sk->sk_user_data;
	if (it)
		queue_work(system_unbound_wq, &it->work);
	read_unlock_bh(&sk->sk_callback_lock);
}

static void hear(struct reach *it)
{
	struct sock *sk = it->sock->sk;

	write_lock_bh(&sk->sk_callback_lock);
	it->data_ready = sk->sk_data_ready;
	it->write_space = sk->sk_write_space;
	it->state_change = sk->sk_state_change;
	sk->sk_user_data = it;
	sk->sk_data_ready = reach_heard;
	sk->sk_write_space = reach_heard;
	sk->sk_state_change = reach_heard;
	write_unlock_bh(&sk->sk_callback_lock);
}

/* Nothing the socket does is heard from here on. */
static void forget(struct reach *it)
{
	struct sock *sk = it->sock->sk;

	write_lock_bh(&sk->sk_callback_lock);
	sk->sk_user_data = NULL;
	sk->sk_data_ready = it->data_ready;
	sk->sk_write_space = it->write_space;
	sk->sk_state_change = it->state_change;
	write_unlock_bh(&sk->sk_callback_lock);
}

/*
 * Connects to the guest's socket, as a stream or, for one that keeps its messages apart, as such.
 * A socket whose program takes no more connections now refuses this one: nothing waits for it.
 */
static int reach_connect(struct reach *it)
{
	static const int types[] = { SOCK_STREAM, SOCK_SEQPACKET };
	struct sockaddr_un address = { .sun_family = AF_UNIX };
	struct socket *sock;
	unsigned long length;
	int error = -EPROTOTYPE;
	size_t i;

	length = hosted_host->reach_path(it->place, address.sun_path,
					 sizeof(address.sun_path) - 1);
	if (!length)
		return -ENOENT;
	for (i = 0; i < ARRAY_SIZE(types); i++) {
		error = sock_create_kern(&init_net, AF_UNIX, types[i], 0, &sock);
		if (error)
			return error;
		error = kernel_connect(sock, (struct sockaddr *)&address,
				       offsetof(struct sockaddr_un, sun_path) + length + 1, O_NONBLOCK);
		if (!error) {
			it->sock = sock;
			it->messages = types[i] != SOCK_STREAM;
			it->drops = it->messages && hosted_host->reach_drops(it->place);
			hear(it);
			return 0;
		}
		sock_release(sock);
		if (error != -EPROTOTYPE)
			break;
	}
	return error;
}

static int send_bytes(struct reach *it, const void *from, size_t length)
{
	struct msghdr msg = { .msg_flags = MSG_DONTWAIT | MSG_NOSIGNAL };
	struct kvec vec = { .iov_base = (void *)from, .iov_len = length };

	return kernel_sendmsg(it->sock, &msg, &vec, 1, length);
}

static int receive(struct reach *it, void *to, size_t room, int flags)
{
	struct msghdr msg = {};
	struct kvec vec = { .iov_base = to, .iov_len = room };

	return kernel_recvmsg(it->sock, &msg, &vec, 1, room, flags | MSG_DONTWAIT);
}

/* Whether the guest's program has ended its side and nothing of it waits to be read. */
static bool guest_ended(struct reach *it)
{
	struct sock *sk = it->sock->sk;

	return (READ_ONCE(sk->sk_shutdown) & RCV_SHUTDOWN) &&
	       skb_queue_empty_lockless(&sk->sk_receive_queue);
}

/* Carries what the host's program sent to the guest's socket. 0 when it waits for more. */
static int from_host(struct reach *it)
{
	unsigned long length;
	const u8 *from;
	size_t size, part;
	int sent;

	for (;;) {
		size = it->got >= HEAD ? get_unaligned_le32(it->head) : 0;
		if (it->got >= HEAD && size > MESSAGE_MOST)
			return -EMSGSIZE;
		/* A whole message that was gathered, or one of no length. */
		if (it->messages && it->got == HEAD + size && (it->message || !size)) {
			sent = send_bytes(it, it->message, size);
			if (sent < 0)
				return sent == -EAGAIN ? 0 : sent;
			kvfree(it->message);
			it->message = NULL;
			it->got = 0;
			continue;
		}
		from = hosted_host->link_waiting(it->link, &length);
		if (!length)
			return 0;
		if (!it->messages) {
			sent = send_bytes(it, from, length);
			if (sent < 0)
				return sent == -EAGAIN ? 0 : sent;
			hosted_host->link_taken(it->link, sent);
			continue;
		}
		if (it->got < HEAD) {
			part = min_t(size_t, length, HEAD - it->got);
			memcpy(it->head + it->got, from, part);
			hosted_host->link_taken(it->link, part);
			it->got += part;
			continue;
		}
		/* A message that lies together where it waits goes from there. */
		if (!it->message && length >= size) {
			sent = send_bytes(it, from, size);
			if (sent < 0)
				return sent == -EAGAIN ? 0 : sent;
			hosted_host->link_taken(it->link, size);
			it->got = 0;
			continue;
		}
		if (!it->message) {
			it->message = kvmalloc(size, GFP_KERNEL);
			if (!it->message)
				return -ENOMEM;
		}
		part = min_t(size_t, length, HEAD + size - it->got);
		memcpy(it->message + it->got - HEAD, from, part);
		hosted_host->link_taken(it->link, part);
		it->got += part;
	}
}

/*
 * Drops the oldest message that waits for the host, when the guest's program is held back by
 * what waits: it cannot send, as its socket's buffer holds as much as it may. Once it could not,
 * messages go until it may send again, which is when its socket wakes it (a quarter of the
 * buffer), so it does not wait for the host either. Whether one went.
 */
static bool shed(struct reach *it)
{
	/* The guest's program's socket, which this one holds while it lives. */
	struct sock *peer = READ_ONCE(unix_peer(it->sock->sk));
	unsigned int waiting, room;
	int got;

	if (!peer)
		return false;
	/* Each message that waits here counts against the socket that sent it. */
	waiting = refcount_read(&peer->sk_wmem_alloc);
	room = READ_ONCE(peer->sk_sndbuf);
	if (waiting > room)
		it->shedding = true;
	else if ((waiting << 2) <= room)
		it->shedding = false;
	if (!it->shedding)
		return false;
	got = receive(it, NULL, 0, MSG_TRUNC);
	if (got < 0 || (!got && guest_ended(it)))
		return false;
	it->dropped++;
	return true;
}

/* Tells the host how many messages were dropped, where it has room for that. */
static int tell_dropped(struct reach *it, u8 *to, unsigned long room)
{
	u32 count = min_t(unsigned long, it->dropped, DROPPED - 1);

	if (room >= HEAD) {
		put_unaligned_le32(DROPPED | count, to);
		hosted_host->link_sent(it->link, HEAD);
	} else {
		hosted_host->link_sent(it->link, 0);
		it->out = kvmalloc(HEAD, GFP_KERNEL);
		if (!it->out)
			return -ENOMEM;
		put_unaligned_le32(DROPPED | count, it->out);
		it->out_length = HEAD;
		it->out_put = 0;
	}
	it->dropped -= count;
	return 0;
}

/*
 * Carries what the guest's program sent to the host. 0 when it waits for more, -ESHUTDOWN once
 * the guest's program ended its side and all it sent is with the host.
 */
static int to_host(struct reach *it)
{
	unsigned long room;
	size_t part;
	int got, size;
	u8 *to;

	for (;;) {
		to = hosted_host->link_space(it->link, &room);
		if (!room) {
			if (it->drops && shed(it))
				continue;
			return 0;
		}
		if (it->out) {
			part = min_t(size_t, room, it->out_length - it->out_put);
			memcpy(to, it->out + it->out_put, part);
			hosted_host->link_sent(it->link, part);
			it->out_put += part;
			if (it->out_put == it->out_length) {
				kvfree(it->out);
				it->out = NULL;
			}
			continue;
		}
		/* Those that went are told of in their place, before what came after them. */
		if (it->dropped) {
			got = tell_dropped(it, to, room);
			if (got)
				return got;
			continue;
		}
		if (!it->messages) {
			got = receive(it, to, room, 0);
			hosted_host->link_sent(it->link, max(got, 0));
			if (got < 0)
				return got == -EAGAIN ? 0 : got;
			if (!got)
				return -ESHUTDOWN;
			continue;
		}
		/* How long the next message is, which is not taken yet. */
		size = receive(it, NULL, 0, MSG_PEEK | MSG_TRUNC);
		if (size < 0 || (!size && guest_ended(it))) {
			hosted_host->link_sent(it->link, 0);
			if (size == -EAGAIN)
				return 0;
			return size ?: -ESHUTDOWN;
		}
		if (room >= HEAD + size) {
			got = receive(it, to + HEAD, size, 0);
			if (got < 0) {
				hosted_host->link_sent(it->link, 0);
				return got == -EAGAIN ? 0 : got;
			}
			put_unaligned_le32(got, to);
			hosted_host->link_sent(it->link, HEAD + got);
			continue;
		}
		/* It goes in pieces, where the host has room. */
		hosted_host->link_sent(it->link, 0);
		it->out = kvmalloc(HEAD + size, GFP_KERNEL);
		if (!it->out)
			return -ENOMEM;
		got = receive(it, it->out + HEAD, size, 0);
		if (got < 0) {
			kvfree(it->out);
			it->out = NULL;
			return got == -EAGAIN ? 0 : got;
		}
		put_unaligned_le32(got, it->out);
		it->out_length = HEAD + got;
		it->out_put = 0;
	}
}

/* Carries what there is to carry. Whether the connection is over. */
static bool step(struct reach *it)
{
	unsigned long state;

	if (!it->sock && reach_connect(it))
		return true;
	if (from_host(it) || to_host(it))
		return true;
	/* The host's program is gone, and the guest's had all it sent. */
	state = hosted_host->link_state(it->link);
	if (state & HOSTED_LINK_BROKEN)
		return true;
	return (state & (HOSTED_LINK_BYTES | HOSTED_LINK_ENDED)) == HOSTED_LINK_ENDED &&
	       !it->message && it->got == 0;
}

static void reach_work(struct work_struct *work)
{
	struct reach *it = container_of(work, struct reach, work);

	if (!it->over) {
		if (!step(it))
			return;
		it->over = true;
		xa_erase_irq(&reaches, it->link);
		if (it->sock) {
			forget(it);
			sock_release(it->sock);
			it->sock = NULL;
		}
		/* What was sent to the host still goes, and then its program sees the end. */
		hosted_host->link_close(it->link);
	}
	/* Nothing has it look again from here on. What already did is the last to have it. */
	if (work_pending(work))
		return;
	kvfree(it->message);
	kvfree(it->out);
	kfree(it);
}

void hosted_reach_interrupt(void)
{
	unsigned long links[16], places[16], count, i;
	struct reach *it;

	do {
		count = hosted_host->reach_came(links, places, ARRAY_SIZE(links));
		for (i = 0; i < count; i++) {
			it = kzalloc(sizeof(*it), GFP_ATOMIC);
			if (it) {
				INIT_WORK(&it->work, reach_work);
				it->link = links[i];
				it->place = places[i];
				if (xa_err(xa_store(&reaches, links[i], it, GFP_ATOMIC))) {
					kfree(it);
					it = NULL;
				}
			}
			/* As a connection that nobody takes. */
			if (!it) {
				hosted_host->link_close(links[i]);
				continue;
			}
			queue_work(system_unbound_wq, &it->work);
		}
	} while (count == ARRAY_SIZE(links));
}

bool hosted_reach_came(unsigned long link)
{
	unsigned long flags;
	struct reach *it;

	xa_lock_irqsave(&reaches, flags);
	it = xa_load(&reaches, link);
	if (it)
		queue_work(system_unbound_wq, &it->work);
	xa_unlock_irqrestore(&reaches, flags);
	return it;
}
