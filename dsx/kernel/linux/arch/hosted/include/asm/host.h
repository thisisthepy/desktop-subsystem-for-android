/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_HOST_H
#define _ASM_HOSTED_HOST_H

/*
 * What the host process gives the kernel when it starts it. The kernel is code of the host's
 * processor in the calling convention Linux has there (System V on x86-64, AAPCS64 on ARM64)
 * whatever the host's operating system is, so every call here is such a call that the host
 * process answers.
 */
/* Why a guest thread left its code. */
struct hosted_left {
	unsigned long reason;
	/*
	 * HOSTED_LEFT_MEMORY: the address that was touched. HOSTED_LEFT_FAULT on x86-64 with the
	 * debug exception (1): what the processor says of it, as the bits of DR6 (0 when it said
	 * nothing). HOSTED_LEFT_FAULT on ARM64: the address the exception was about (FAR), or 0.
	 */
	unsigned long address;
	/*
	 * HOSTED_LEFT_MEMORY: HOSTED_ACCESS_* of the touch. HOSTED_LEFT_FAULT: the vector on x86-64,
	 * the syndrome (ESR) on ARM64. HOSTED_LEFT_BROKEN: what the call returned, and `address`
	 * holds its number.
	 */
	unsigned long detail;
};

#define HOSTED_LEFT_SYSCALL	1UL
/* The code touched an address in a way nothing attached there allows. */
#define HOSTED_LEFT_MEMORY	2UL
/* The processor raised an exception. */
#define HOSTED_LEFT_FAULT	3UL
#define HOSTED_LEFT_INTERRUPT	4UL
/* The host cannot run the thread any more. */
#define HOSTED_LEFT_GONE	5UL
/*
 * The host's kernel broke off a call it carried out for the thread itself, to give the thread
 * to the kernel (kernel/pass.c). The registers stand after the call's instruction.
 */
#define HOSTED_LEFT_BROKEN	6UL
/*
 * The host let the thread go: its code, and the calls the host's kernel carries out for it, run
 * on the host with no processor of the kernel's. The task waits until the thread asks for
 * something (guest_wait), and runs it again then, which brings what it asked.
 */
#define HOSTED_LEFT_AWAY	7UL

/* What guest_wait says: the host keeps the task from now on, the thread asked, or it kept it. */
#define HOSTED_WAIT_KEPT	0UL
#define HOSTED_WAIT_ASKED	1UL
#define HOSTED_WAIT_HELD	2UL

/*
 * The calls on a passed descriptor that the host's kernel carries out (pass_file,
 * pass_rights): reads and writes of a stream, reads and writes at a place the call names,
 * fsync and fdatasync, and the device requests allowed one by one (pass_command).
 */
#define HOSTED_PASS_READ	1UL
#define HOSTED_PASS_WRITE	2UL
#define HOSTED_PASS_READ_AT	4UL
#define HOSTED_PASS_WRITE_AT	8UL
#define HOSTED_PASS_SYNC	16UL
#define HOSTED_PASS_IOCTL	32UL

/*
 * What the host says of a file. The id and the moment it was made name it while it exists. A
 * host that never gives an id twice says 0 for the moment.
 */
struct hosted_about {
	unsigned long id;
	/* When it was made, read and changed, in nanoseconds since 1970. */
	long born;
	long read;
	long changed;
	unsigned long size;
	/* HOSTED_FILE or HOSTED_FOLDER. */
	unsigned int kind;
	unsigned int links;
	/* 1 when the host lets nobody write it. */
	unsigned int read_only;
	unsigned int unused;
};

#define HOSTED_FILE	1U
#define HOSTED_FOLDER	2U

/* What a file is opened to do (file_open), either or both, and the place of its end. */
#define HOSTED_READ	1UL
#define HOSTED_WRITE	2UL
/* With both: read and written past the host's cache, in whole sectors at their places. */
#define HOSTED_DIRECT	4UL
#define HOSTED_END	(~0UL)
/* A time that is to stay as it is (file_set_times). */
#define HOSTED_STAYS	LONG_MIN

/* A name in a folder (file_list). The next one begins at the multiple of 8 after it. */
struct hosted_name {
	unsigned long id;
	unsigned int kind;
	unsigned int length;
	char name[];
};

/*
 * Where the bytes of one page of the kernel's memory are. `space` is 0 when they are there, or
 * the host's number for the address space whose process has them in its own memory, or
 * HOSTED_PAGE_NEW when they are zeros that nobody has written anywhere. The kernel writes only
 * the last, for a page it has just taken for a process; `guest` is the host's to use.
 */
struct hosted_owner {
	unsigned long space;
	unsigned long guest;
};

#define HOSTED_PAGE_NEW		(~0UL)

/* An address of the network: four bytes of an IPv4 address, or sixteen. */
struct hosted_address {
	unsigned char bytes[16];
	unsigned int scope;
	unsigned short port;
	unsigned short ipv6;
};

/*
 * An echo request of ICMP that goes through the host, or what came back for one. The host makes
 * the request's header itself and has no socket for it, so the guest says the parts it numbers.
 */
struct hosted_echo {
	struct hosted_address peer;	/* where it goes, or who answered or told of an error */
	struct hosted_address target;	/* where the request that came back went */
	unsigned short sequence;	/* the request's, as the program numbered it */
	unsigned char ttl;		/* hops it may take, or the answer had left (0: unsaid) */
	unsigned char tos;
	unsigned char dont_fragment;
	unsigned char type;		/* of the answer, as ICMP or ICMPv6 has it */
	unsigned char code;
	unsigned char options_length;	/* how many bytes of `options` are IPv4's options */
	unsigned int info;		/* what an error says more: the size that fits, or 0 */
	/*
	 * How many bytes the requests of the socket that wait for their answers may keep: the
	 * socket's send buffer, as its program set it. A request waits until its answer comes, or
	 * until its socket is closed or its requests keep more than that: the oldest are given up
	 * on then, and a send never fails for it.
	 */
	unsigned int room;
	/* The options of IPv4 of the request, or of its answer, as the header has them. */
	unsigned char options[40];
};

/*
 * An address of the host's on one of its networks. The network has the number `index` with the
 * host and is called `name` in the guest.
 */
struct hosted_network {
	unsigned char bytes[16];
	unsigned int index;
	unsigned int mtu;
	unsigned char prefix;	/* how many bits of it its neighbours share */
	unsigned char ipv6;
	unsigned short flags;	/* HOSTED_NETWORK_* */
	char name[16];
};

#define HOSTED_NETWORK_TEMPORARY	1	/* made up for a while */
#define HOSTED_NETWORK_DEPRECATED	2	/* not for new connections */

/* HOSTED_REGISTERS and HOSTED_DEBUG_WORDS are the processor's. */
#ifdef CONFIG_HOSTED_ARM64
#include <asm/processor_arm64.h>
#else
#include <asm/processor_x86_64.h>
#endif

/*
 * The table itself: every value and call the host gives, in the order they lie in memory. It is
 * generated from dsx/kernel/host_table.calls, as the host's side is.
 */
#include <asm/host_table.h>

/* How many bytes the key of a disk is (disk_key). */
#define HOSTED_DISK_KEY	32

/* A piece of the kernel's memory, which the host gives a process as a whole. */
#define HOSTED_PIECE_SHIFT	16

#define HOSTED_WORD_CMPXCHG	16UL
/* Reads the word as the process sees it, writing nothing. */
#define HOSTED_WORD_LOAD	17UL

/* The pieces memory is shared with the host in: as many bytes as the host maps at a time. */
#define HOSTED_SHARE_PIECE	(64UL << 10)

#define HOSTED_LINK_BYTES	1UL	/* some came and wait */
#define HOSTED_LINK_SPACE	2UL	/* more can be sent */
#define HOSTED_LINK_MADE	4UL	/* the program answered */
#define HOSTED_LINK_ENDED	8UL	/* no more come than wait */
#define HOSTED_LINK_BROKEN	16UL	/* what is sent goes nowhere */

/* How a socket for datagrams is to have its address. */
#define HOSTED_DATAGRAM_EXACT	1	/* with that port, or not at all */
#define HOSTED_DATAGRAM_SHARED	2	/* others that want it so too may have the same */
#define HOSTED_DATAGRAM_V6ONLY	4	/* one for IPv6 is not for IPv4 as well */

/* What can be set of a connection that leaves the computer. */
#define HOSTED_SOCKET_NODELAY	1UL	/* 1 sends small pieces at once */
#define HOSTED_SOCKET_KEEPALIVE	2UL	/* HOSTED_KEEPALIVE(), or 0 for never */
#define HOSTED_SOCKET_RESET	3UL	/* closing it breaks the connection off */
#define HOSTED_SOCKET_WHOLE	4UL	/* 1 never sends a datagram in pieces */
#define HOSTED_SOCKET_BROADCAST	5UL	/* 1 may send to everybody on a network */
/*
 * Asks after so many quiet seconds whether the other side is there, again after `again` seconds
 * without an answer, and takes it for gone after so many questions.
 */
#define HOSTED_KEEPALIVE(quiet, again, questions)	((unsigned long)(u32)(quiet) | \
	(unsigned long)min_t(u32, again, U16_MAX) << 32 | \
	(unsigned long)min_t(u32, questions, U8_MAX) << 48)
/*
 * How datagrams to a group go, for IPv4 and for IPv6: the host's network, 0 for the one it
 * chooses, from bit 32 on how many networks they cross at most, and bit 40 when the members on
 * this computer get them too.
 */
#define HOSTED_SOCKET_GROUPS4	6UL
#define HOSTED_SOCKET_GROUPS6	7UL
#define HOSTED_GROUPS_HOPS	32
#define HOSTED_GROUPS_HERE	(1UL << 40)

#define HOSTED_READY_SHIFT	16	/* a part of memory_ready */

#define HOSTED_ACCESS_READ	1U
#define HOSTED_ACCESS_WRITE	2U
#define HOSTED_ACCESS_EXECUTE	4U

#define HOSTED_IRQ_TIMER	1UL
/* What one processor asks of another (interrupt_send). */
#define HOSTED_IRQ_RESCHEDULE	2UL
#define HOSTED_IRQ_CALL		4UL
#define HOSTED_IRQ_STOP		8UL
/* Bytes for the console wait at the host (input). Only the first processor gets it. */
#define HOSTED_IRQ_INPUT	16UL
/* A processor's own work for when it takes interrupts. It sets the bit itself. */
#define HOSTED_IRQ_WORK		32UL
/* Connections are in another state (link_news). Only the first processor gets it. */
#define HOSTED_IRQ_LINK		64UL
/* The host asks the kernel to power off. Only the first processor gets it. */
#define HOSTED_IRQ_POWER	128UL
/* The host has other addresses (networks). Only the first processor gets it. */
#define HOSTED_IRQ_NETWORK	256UL
/* A watch of the host's memory pressure fired (pressure_news). Only the first processor gets it. */
#define HOSTED_IRQ_PRESSURE	512UL
/* An object of the host's GPU is ready (device_news). Only the first processor gets it. */
#define HOSTED_IRQ_DEVICE	1024UL
/* A thread that was let go asked for something (guests_woken). Only the first processor gets it. */
#define HOSTED_IRQ_GUEST	2048UL

/* The code the kernel halts with when it panicked. */
#define HOSTED_HALT_PANIC	2

extern const struct hosted_host *hosted_host;

/*
 * Stop the kernel at a part of the architecture that is not written yet, and say which. A
 * part that is missing never returns as if it had worked.
 */
/* The timer ran out: called with interrupts off, inside irq_enter(). */
void hosted_timer_interrupt(void);

/* Gives the calling processor, `cpu`, its timer. */
void hosted_timer_start(unsigned int cpu);

/* The calling processor stops for good, as another one asked: its thread leaves the kernel. */
void hosted_stop_this_cpu(void) __attribute__((noreturn));

/* Stops the other processors, then ends the kernel with `code`. */
void hosted_halt(int code) __attribute__((noreturn));

void hosted_not_yet(const char *what) __attribute__((noreturn));

struct console;
struct tty_driver;

/* The terminal behind the kernel's console, for /dev/console. NULL until it is made. */
struct tty_driver *hosted_console_device(struct console *console, int *index);

/* Wakes those who wait for connections the host has news of (HOSTED_IRQ_LINK). */
#ifdef CONFIG_NET
void hosted_link_interrupt(void);
#else
static inline void hosted_link_interrupt(void)
{
}
#endif

/* Has the host asked for its addresses again (HOSTED_IRQ_NETWORK). */
#ifdef CONFIG_INET
void hosted_network_interrupt(void);
#else
static inline void hosted_network_interrupt(void)
{
}
#endif

/* Wakes those who wait on the host's memory pressure (HOSTED_IRQ_PRESSURE). */
#ifdef CONFIG_PROC_FS
void hosted_pressure_interrupt(void);
#else
static inline void hosted_pressure_interrupt(void)
{
}
#endif

/* Wakes those who wait on objects of the host's GPU (HOSTED_IRQ_DEVICE). */
void hosted_device_interrupt(void);

/* Wakes the tasks whose threads were let go and asked for something (HOSTED_IRQ_GUEST). */
void hosted_guest_interrupt(void);

/* Takes the bytes the host has for the console into its terminal (HOSTED_IRQ_INPUT). */
#ifdef CONFIG_TTY
void hosted_console_input(void);
#else
static inline void hosted_console_input(void)
{
}
#endif

#endif
