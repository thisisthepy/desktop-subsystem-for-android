/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * Generated from dsx/kernel/host_table.calls by dsx/kernel/host_table_generate.rs. Do
 * not edit: change host_table.calls, then write this file again with
 * UPDATE_HOST_TABLE=1 cargo test -p dsx-kernel --test host_table.
 */
#ifndef _ASM_HOSTED_HOST_TABLE_H
#define _ASM_HOSTED_HOST_TABLE_H

struct hosted_host {
	/* The kernel's physical memory: where it begins in the host process, and its size. */
	unsigned long memory_base;
	unsigned long memory_size;
	/*
	 * The range of addresses the kernel may map other memory in. The records it keeps of
	 * its pages are there too.
	 */
	unsigned long vmalloc_start;
	unsigned long vmalloc_end;
	/* The kernel's command line. */
	const char *command_line;
	/* Write text where the host process shows the kernel's messages. */
	void (*print)(const char *text, unsigned long length);
	/* End the kernel, and the host process with it. */
	void (*halt)(int code) __attribute__((noreturn));
	/*
	 * The interrupts that wait for each of the kernel's processors: a word each, side by
	 * side from the first processor's, and a bit each in it (HOSTED_IRQ_*). The host process
	 * sets a bit from any of its threads; a processor takes the bits it finds in its own
	 * word and clears them, when it takes interrupts. The kernel starts the processors
	 * after the first (processor_start), and each reads its own word.
	 */
	unsigned long *pending;
	/* Nanoseconds since some moment that does not change, never going back. */
	unsigned long (*clock)(void);
	/*
	 * Set HOSTED_IRQ_TIMER in the calling processor's word once, that many nanoseconds from
	 * now, in place of whatever that processor asked before. 0 asks for nothing. Each
	 * processor is a thread of the host process, and the host knows which one calls.
	 */
	void (*timer)(unsigned long nanoseconds);
	/*
	 * Return when an interrupt waits for the calling processor. It has nothing to run until
	 * then.
	 */
	void (*idle)(void);
	/*
	 * An address space of guest processes, as the host holds it. space_open gives a new,
	 * empty one, or 0 when the host has no room for it; space_close ends one. The kernel
	 * gives each space `queue_pages` zeroed pages of its physical memory from byte
	 * `queue_at`, which are the host's to use while the space lives. space_map
	 * puts `pages` pages of the kernel's physical memory from byte `at` at the address
	 * `guest`, in place of whatever was there, for the process to use as `access` says
	 * (HOSTED_ACCESS_*). space_unmap leaves nothing at `guest` for `pages` pages.
	 *
	 * With `shared`, space_close ends a space whose pages another one may have: those whose
	 * bytes are in the process's own memory (page_owners) are brought first.
	 */
	unsigned long (*space_open)(unsigned long queue_at, unsigned long queue_pages);
	void (*space_close)(unsigned long space, unsigned long shared);
	void (*space_map)(unsigned long space, unsigned long guest, unsigned long pages, unsigned long at, unsigned int access);
	void (*space_unmap)(unsigned long space, unsigned long guest, unsigned long pages);
	/*
	 * A thread of a guest process, as the host runs it. guest_open gives a new one in
	 * `space`, or 0 when the host cannot run one; guest_close ends one.
	 *
	 * guest_run runs the thread's code until it needs the kernel, and says why in `left`.
	 * `registers` are the thread's, as struct pt_regs and the FS and GS bases after it
	 * (HOSTED_REGISTERS words). With `set` the thread runs on with exactly these; without,
	 * it runs on as it stands, with the word at ax as its system call's result if it left
	 * for a system call. When it leaves for a system call, the host writes the number at
	 * orig_ax, the six arguments and ip, and nothing else: guest_registers writes all the
	 * registers when the kernel needs them, and returns 0 if the thread is gone. The host
	 * never writes orig_ax then, nor cs and ss, which are the kernel's to say.
	 *
	 * guest_run also returns, with HOSTED_LEFT_INTERRUPT, when an interrupt waits: before
	 * the code runs if one waits already, and out of the running code when one arrives.
	 *
	 * With HOSTED_LEFT_FAULT, `left` says which exception: on x86-64 its vector in detail, and
	 * for the debug exception (1) DR6's bits in address; on ARM64 its syndrome (ESR) in detail
	 * and the address it was about (FAR) in address, 0 where the exception has none.
	 *
	 * On ARM64 the registers are struct pt_regs (x0 to x30, sp, pc, pstate, orig_x0 and
	 * syscallno), then TPIDR_EL0 and TPIDR2_EL0. The word at x0 takes a system call's result.
	 * When the thread leaves for a system call, the host writes x0 to x5, x8 and pc, and
	 * nothing else: it never writes orig_x0 or syscallno, which are the kernel's to keep.
	 */
	unsigned long (*guest_open)(unsigned long space);
	void (*guest_close)(unsigned long thread);
	void (*guest_run)(unsigned long thread, unsigned long *registers, unsigned long set, struct hosted_left *left);
	unsigned long (*guest_registers)(unsigned long thread, unsigned long *registers);
	/*
	 * The addresses a guest process has, from the first to the one after the last: what
	 * the host's compartments give. The kernel hands out nothing outside them.
	 */
	unsigned long user_start;
	unsigned long user_end;
	/*
	 * A thread's extended state: its floating point and vector registers, as a signal's frame
	 * holds them. On x86-64 that is an XSAVE area in the standard form. On ARM64 it is records
	 * of struct sigcontext's reserved space, one after another, each with its magic and size as
	 * ARM64's Linux writes them: fpsimd_context first, then those of SVE, SME's ZA and ZT, and
	 * FPMR, as the thread has them, and no record of another kind and no end record. Each record's
	 * size is a multiple of 16, and `features` is 0.
	 *
	 * guest_extended writes it into the kernel's memory at physical address `at`, where
	 * `capacity` bytes are free, writes which parts the area has (the bits of XCR0) to
	 * `features`, and returns the area's length: 0 when the thread is gone or the area
	 * does not fit. guest_set_extended replaces the thread's state with the `length` bytes
	 * at `at`, and returns 0, with the thread as it was, when the area is not one the
	 * thread can have.
	 */
	unsigned long (*guest_extended)(unsigned long thread, unsigned long at, unsigned long capacity, unsigned long *features);
	unsigned long (*guest_set_extended)(unsigned long thread, unsigned long at, unsigned long length);
	/*
	 * The kernel's own mappings between vmalloc_start and vmalloc_end. The kernel's code is
	 * code of the host process, so a page the kernel maps there has to be at that address
	 * in the host process. kernel_map puts `pages` pages of the kernel's physical memory
	 * from byte `at` at `address`, in place of whatever was there, and returns 0 when the
	 * host cannot. kernel_unmap leaves nothing at `pages` pages from `address`; pages that
	 * had nothing stay so.
	 */
	unsigned long (*kernel_map)(unsigned long address, unsigned long pages, unsigned long at, unsigned int access);
	void (*kernel_unmap)(unsigned long address, unsigned long pages);
	/*
	 * The kernel's processors. Each is a thread of the host process, and the thread that
	 * entered the kernel is the first. There may be `processors` of them. processor_start
	 * starts processor `processor` on a new thread, which enters the kernel at `entry` with
	 * this table as the first did, and returns 0 when the host cannot. processor_stop ends
	 * the calling processor for good: its thread leaves the kernel. The kernel ends when one
	 * processor halts, and it stops the others first.
	 */
	unsigned long processors;
	unsigned long (*processor_start)(unsigned long processor, unsigned long entry);
	void (*processor_stop)(void) __attribute__((noreturn));
	/*
	 * Set `interrupts` in the word of waiting interrupts of `processor` (pending), and bring
	 * that processor to them: out of its idle wait, or out of the code of a guest thread.
	 */
	void (*interrupt_send)(unsigned long processor, unsigned long interrupts);
	/*
	 * Bytes typed for the kernel's console, in the order they came: up to `capacity` of them
	 * into `buffer`. Returns how many, 0 when none waits. The host sets HOSTED_IRQ_INPUT in
	 * the first processor's word when bytes come, and when the kernel starts with bytes
	 * already waiting.
	 */
	unsigned long (*input)(char *buffer, unsigned long capacity);
	/*
	 * The process whose only thread is `thread` leaves the space `from` for `to`, in which
	 * nothing has run yet: it runs another program. The host may go on with what it has for
	 * the process. The kernel still closes the thread and `from`.
	 */
	void (*space_pass)(unsigned long from, unsigned long to, unsigned long thread);
	/*
	 * Return when every change of `space` before this call holds for all its threads, also
	 * for one whose code runs on another processor. Without it such a thread has the changes
	 * when it next leaves its code. The kernel calls it before it uses pages it took away
	 * for something else.
	 */
	void (*space_settle)(unsigned long space);
	/*
	 * The folders the host shares with the guest, and the files in them, which the host
	 * opens and reads with its own calls. Each call returns a negative error number when it
	 * fails.
	 *
	 * folder_find gives the number of the folder called `name`. A path is the names from
	 * that folder, each after a '/', and '/' is the folder itself. file_look says what is at
	 * a path, and file_open opens it as well to do `how` with it, and writes a number for the open
	 * file to `open`, which holds until file_close. file_about says what the host knows of
	 * an open file now, also when its name is gone.
	 *
	 * file_read reads up to `length` bytes from byte `at` and returns how many: fewer only
	 * where the file ends. file_list writes names of an open folder, from number `from` on
	 * and as many as fit (struct hosted_name), and returns how many bytes they take: 0 after
	 * the last. The host reads the names when `from` is 0 and keeps them until then again.
	 * folder_space says how large the folder's disk is and what is free of it, in bytes.
	 */
	long (*folder_find)(const char *name, unsigned long length);
	long (*folder_space)(unsigned long folder, unsigned long *total, unsigned long *free);
	long (*file_look)(unsigned long folder, const char *path, unsigned long length, struct hosted_about *about);
	long (*file_open)(unsigned long folder, const char *path, unsigned long length, unsigned long how, struct hosted_about *about, unsigned long *open);
	void (*file_close)(unsigned long open);
	long (*file_about)(unsigned long open, struct hosted_about *about);
	long (*file_read)(unsigned long open, unsigned long at, char *bytes, unsigned long length);
	long (*file_list)(unsigned long open, unsigned long from, char *names, unsigned long room);
	/*
	 * When an instruction from `from` up to `to` touches memory that is not there, the
	 * processor goes on at `at`, with what it had in its registers except for the second
	 * argument's (rsi on x86-64, x1 on ARM64), which the host may change. Any other
	 * such touch by the kernel's code ends the kernel. The kernel says it once.
	 */
	void (*fault_continue)(unsigned long from, unsigned long to, unsigned long at);
	/*
	 * Changes to the host's files, which fail as the calls above do.
	 *
	 * file_write writes at byte `at`, or after the last byte of the file when that is
	 * HOSTED_END, and returns how many bytes were written: fewer when the disk is full.
	 * file_resize makes an open file `size` bytes long, and file_sync returns when an open
	 * file, or the names of an open folder, are on the disk.
	 *
	 * file_make makes an empty file or a folder where nothing is. file_remove takes a file's
	 * name away, or an empty folder. file_rename gives what is at `from` the name `to`, and
	 * fails when something has that name already unless `replace`.
	 *
	 * file_set_times sets when a file was read and changed, and file_set_read_only whether
	 * the host lets nobody write it. Both are for the file `id`: when another one has the
	 * name, or none, it is the one that is open to be written. file_is_spelled returns 1 when the last name of the path
	 * is spelled as the host keeps it, and 0 when the host finds a file by it all the same.
	 */
	long (*file_write)(unsigned long open, unsigned long at, const char *bytes, unsigned long length);
	long (*file_resize)(unsigned long open, unsigned long size);
	long (*file_sync)(unsigned long open);
	long (*file_make)(unsigned long folder, const char *path, unsigned long length, unsigned long kind, struct hosted_about *about);
	long (*file_remove)(unsigned long folder, const char *path, unsigned long length, unsigned long kind);
	long (*file_rename)(unsigned long folder, const char *from, unsigned long from_length, const char *to, unsigned long to_length, unsigned long replace);
	long (*file_set_times)(unsigned long folder, const char *path, unsigned long length, unsigned long id, long read, long changed);
	long (*file_set_read_only)(unsigned long folder, const char *path, unsigned long length, unsigned long id, unsigned long on);
	long (*file_is_spelled)(unsigned long folder, const char *path, unsigned long length);
	/*
	 * Keeps room on the disk for `length` bytes of an open file from byte `at` on, and makes
	 * the file that long if it is shorter.
	 */
	long (*file_reserve)(unsigned long open, unsigned long at, unsigned long length);
	/*
	 * How many bytes of addresses follow physical memory, for the pages of files that
	 * programs map. Nothing is there until the host is asked to show a part of a file.
	 */
	unsigned long file_room;
	/*
	 * Shows 64 KiB of an open file from byte `from` at `at`, which counts from the start of
	 * physical memory and is behind it, where nothing is shown: the pages are the host's own
	 * of the file. `file` is any number that is this file's and no other's while some of it
	 * is shown. With `write` the pages may be written, and the file is open for that. Returns
	 * how many bytes are shown, whole pages, fewer where the file ends, and fails as the
	 * calls above do.
	 *
	 * file_hide shows nothing at `at` any more. No address space has a page of it by then.
	 * The host refuses to shorten a file that some of is shown.
	 */
	long (*file_show)(unsigned long open, unsigned long file, unsigned long from, unsigned long at, unsigned long write);
	void (*file_hide)(unsigned long at);
	/*
	 * The kernel has no use for `length` bytes of its memory from byte `at` now, whole pages
	 * that no address space has any more. What is in them is lost, and the host uses their
	 * memory for something else until the kernel touches them again: they are zeroes then.
	 * A part of 64 KiB that is free as a whole is not ready any more (memory_ready): the host
	 * has back what it set aside for it too, and every guest process lets go of it.
	 * Returns 0 when the host kept them.
	 */
	unsigned long (*memory_free)(unsigned long at, unsigned long length);
	/*
	 * Writes `count` words that nobody can foresee to `words`, from the host's own source of
	 * them. Returns 0, with nothing said of what is in `words`, when the host has none.
	 */
	unsigned long (*random)(unsigned long *words, unsigned long count);
	/*
	 * An entry for each page of the kernel's memory, or NULL on a host that keeps all of
	 * them there. The host may put a page that is HOSTED_PAGE_NEW into the memory of the
	 * process it is mapped for.
	 *
	 * page_bring returns when the bytes of the page at `at` are in the kernel's memory, and
	 * they stay there. It may be called with any lock held. `thread` is the guest thread that
	 * waits for the calling task, 0 for none: if the page is its process's, the host asks it,
	 * which is sooner done than to wake another one. page_drop says that the `pages`
	 * pages from `at` are free: no address space has them, and their bytes are lost.
	 */
	struct hosted_owner *page_owners;
	void (*page_bring)(unsigned long at, unsigned long thread);
	void (*page_drop)(unsigned long at, unsigned long pages);
	/*
	 * The first files of the guest, which the kernel unpacks beside those it carries inside
	 * itself: an archive in its memory at physical address `first_files`, where a page begins,
	 * of so many bytes. 0 bytes when there are none.
	 */
	unsigned long first_files;
	unsigned long first_files_size;
	/*
	 * Makes `length` bytes of an open file from byte `at` on zeros, and gives their room on
	 * the host's disk back. The file stays as long as it is. The host gives room back in
	 * pieces of its own size, 64 KiB at most.
	 */
	long (*file_clear)(unsigned long open, unsigned long at, unsigned long length);
	/*
	 * Nanoseconds since 1970 began, in UTC, by the clock the host shows its user, or 0 when
	 * that is set before then. Unlike `clock` it moves when the host's clock is set.
	 */
	unsigned long (*wall_clock)(void);
	/*
	 * Which parts of the kernel's memory the host has ready: a bit for each 64 KiB, or NULL on
	 * a host that has all of it ready. memory_commit has the host make `length` bytes from
	 * byte `at` ready, and sets their bits. The kernel does so for what it allocates. A touch
	 * of a part that is not ready works too, but the host reports it on the stack the touch is
	 * made on, and takes up to 12 KiB there.
	 */
	const unsigned long *memory_ready;
	void (*memory_commit)(unsigned long at, unsigned long length);
	/*
	 * Connections to programs of the host. link_name puts what the guest calls program `index`,
	 * counted from 0, in `name` and returns its length, at most `capacity`, or 0 when there is
	 * no such program. link_open begins a connection to the one of that name and returns the
	 * connection's number, or -ENOENT; link_state says what it is in (HOSTED_LINK_*). link_space says where bytes to be sent go and how many, and link_sent
	 * that so many are there; link_waiting where those that came are, and link_taken that so
	 * many are not needed any more. One caller at a time does either. link_end has the host's
	 * program see the end after what was sent, and link_close that and gives up the number. The
	 * host sets HOSTED_IRQ_LINK in the first processor's word when connections are in another
	 * state, and link_news takes their numbers, up to `capacity`, and returns how many.
	 * None of these waits.
	 */
	unsigned long (*link_name)(unsigned long index, char *name, unsigned long capacity);
	long (*link_open)(const char *name, unsigned long length);
	unsigned long (*link_state)(unsigned long link);
	void *(*link_space)(unsigned long link, unsigned long *length);
	void (*link_sent)(unsigned long link, unsigned long length);
	const void *(*link_waiting)(unsigned long link, unsigned long *length);
	void (*link_taken)(unsigned long link, unsigned long length);
	void (*link_end)(unsigned long link);
	void (*link_close)(unsigned long link);
	unsigned long (*link_news)(unsigned long *links, unsigned long capacity);
	/*
	 * Connections that leave the computer. socket_connect begins a TCP connection to `to`, from
	 * the address `from` unless that is NULL, and returns its number as link_open does, or a
	 * negative error number. The socket is the host's own and one of the process of the guest
	 * thread `thread`, which waits for the calling task: to the host that process reaches the
	 * network with it. socket_here writes this side's address once the connection is made.
	 *
	 * link_error says why a connection ended that did not end well, as a positive error number,
	 * and 0 from then on. link_counts says how many bytes came and were not taken, and how many
	 * were sent and have not gone. link_finish has the other side see the end after what was
	 * sent, and bytes still come. link_set sets one of HOSTED_SOCKET_*. None of these waits,
	 * but for the host to make the socket.
	 */
	long (*socket_connect)(unsigned long thread, const struct hosted_address *from, const struct hosted_address *to);
	long (*socket_here)(unsigned long link, struct hosted_address *here);
	long (*link_error)(unsigned long link);
	void (*link_counts)(unsigned long link, unsigned long *came, unsigned long *waits);
	void (*link_finish)(unsigned long link);
	void (*link_set)(unsigned long link, unsigned long which, unsigned long value);
	/*
	 * Datagrams that leave the computer. datagram_open gets a socket as socket_connect does,
	 * at the address `at`, and returns a number as for a connection, or a negative error
	 * number. The host chooses the port when `at` has none. `wanted` is of HOSTED_DATAGRAM_*.
	 * socket_here says its address, link_state says HOSTED_LINK_SPACE while the host takes datagrams, link_set and
	 * link_close are as for a connection, and the same interrupt tells of news.
	 *
	 * datagram_peer has datagrams come from one address alone and go there, or from anyone
	 * again with NULL. datagram_send sends one, to the peer when `to` is NULL; -EAGAIN while
	 * the host takes none. datagram_receive takes the next and returns its length, or a negative
	 * error number. Only a call that returned -EAGAIN has the interrupt tell of the next one.
	 */
	long (*datagram_open)(unsigned long thread, const struct hosted_address *at, unsigned long wanted);
	long (*datagram_peer)(unsigned long link, const struct hosted_address *to);
	long (*datagram_send)(unsigned long link, const struct hosted_address *to, const void *bytes, unsigned long length);
	long (*datagram_receive)(unsigned long link, void *to, unsigned long room, struct hosted_address *from);
	/*
	 * Connections that come in. socket_bind takes the address `at` of the host for a socket of
	 * the process as socket_connect does, with a port the host chooses when it has none, and
	 * returns a number as for a connection, or a negative error number. With `ipv6_alone` the
	 * address that stands for all is not for IPv4 as well. socket_here says the address.
	 * socket_listen lets others connect to it, and the host keeps so many of them.
	 *
	 * link_state says HOSTED_LINK_BYTES while one waits, and the interrupt tells of it.
	 * socket_accept returns its number, a connection's like any other, and writes whose it is.
	 * -EAGAIN when there is none, and -ECONNABORTED when it left again. link_close gives
	 * the address up.
	 */
	long (*socket_bind)(unsigned long thread, const struct hosted_address *at, unsigned long ipv6_alone);
	long (*socket_listen)(unsigned long thread, unsigned long place, unsigned long backlog);
	long (*socket_accept)(unsigned long thread, unsigned long place, struct hosted_address *from);
	/*
	 * The addresses of the host, those it would rather reach the internet by first: as many as
	 * there is `room` for in `to`. Returns how many there are. The host sets HOSTED_IRQ_NETWORK
	 * in the first processor's word when there are others. It does not wait.
	 */
	unsigned long (*networks)(struct hosted_network *to, unsigned long room);
	/*
	 * The socket for datagrams hears what is sent to the group at the address `group`, on the
	 * host's network of its `scope`, or not any more with `join` 0. 0, or a negative error
	 * number.
	 */
	long (*datagram_group)(unsigned long link, const struct hosted_address *group, unsigned long join);
	/*
	 * Names are answered by the host, which is asked by the process of the guest thread
	 * `thread`, any one there is. Returns a number as link_open does, for a connection that is
	 * made already, or a negative error number. A DNS message goes over it as over TCP, behind
	 * its length in two bytes, and its answer comes back so: one a program takes in a datagram,
	 * with `datagrams`. The end comes without one when there is no answer.
	 */
	long (*names_open)(unsigned long thread, unsigned long datagrams);
	/*
	 * A connection to the proxy that the process of the guest thread `thread` is, any one
	 * there is, for a program of the guest. Returns a number as link_open does, for a connection
	 * that is made already, or a negative error number. Once the beginning of a request has
	 * been sent over it (a CONNECT, or a request for a whole address), the process finds the
	 * way there as the host's settings have it, and the connection goes there from then on.
	 */
	long (*proxy_open)(unsigned long thread);
	/*
	 * Echo requests of ICMP (IPv4) or ICMPv6 (`ipv6`), which the process of the guest thread
	 * `thread` sends to the host, any one there is. echo_open returns a number as for a
	 * connection, or a negative error number; link_close is as for one, and the same interrupt
	 * tells of news. echo_send sends `length` bytes after the request's header, as `echo` says,
	 * for the guest thread `thread`, whose process opens the host another handle for the socket
	 * when there is to be one: 0, or a negative error number. echo_receive takes what came
	 * back for one into `echo`, and the bytes of an answer into `to`: their length, or a
	 * negative error number. -EAGAIN when nothing is there; only such a call has the interrupt
	 * tell of the next one.
	 */
	long (*echo_open)(unsigned long thread, unsigned long ipv6);
	long (*echo_send)(unsigned long link, unsigned long thread, const struct hosted_echo *echo, const void *bytes, unsigned long length);
	long (*echo_receive)(unsigned long link, struct hosted_echo *echo, void *to, unsigned long room);
	/*
	 * The bytes of a page that one process alone uses, where the host keeps them: in that
	 * process's memory (page_owners). page_reach reads (`write` 0) or writes `length` bytes
	 * at `bytes`, of the kernel's own, from byte `at` of the kernel's memory, inside one page.
	 * page_copy puts a copy of the page at `from` into the page at `to`, which the kernel just
	 * took for the process of the guest thread `thread` alone, in that process's memory: `to` is
	 * its own from then on. With `thread` 0 the copy is for the process whose own page `from`
	 * is (the kernel moves the page). Both return 0 when the host did not, and the kernel
	 * brings the page and does it itself. Either may be called with any lock held.
	 */
	unsigned long (*page_reach)(unsigned long at, void *bytes, unsigned long length, unsigned long write);
	unsigned long (*page_copy)(unsigned long to, unsigned long from, unsigned long thread);
	/*
	 * page_copy_for is page_copy for the address space `space` (mm->context.space), whose
	 * process does not run now: the child of a fork. The host keeps a copy for a space with no
	 * process yet in mind, and moves it into that process's memory when the process starts;
	 * it returns 0 then, and the kernel makes the copy itself.
	 */
	unsigned long (*page_copy_for)(unsigned long to, unsigned long from, unsigned long space);
	/*
	 * A futex's atomic operation on the word at `address` of the process of the guest thread
	 * `thread`, which waits in the kernel: done by that thread, in the process's own memory,
	 * where a word of a page that is the process's own is. `op` is a FUTEX_OP_* with `operand`,
	 * or HOSTED_WORD_CMPXCHG, which writes `operand` where the word held `expected`. Returns
	 * what the word held before, with bit 32 set; 0 when the thread did not, and the kernel
	 * brings the page and does it itself.
	 */
	unsigned long (*user_word)(unsigned long thread, unsigned long address, unsigned long op, unsigned long operand, unsigned long expected);
	/*
	 * The page at `at`, whose bytes are in the kernel's memory, goes into the memory of the
	 * process of the address space `space`, the only one that maps it, at `address`: the kernel
	 * took it to use it and is done. No table maps it meanwhile (a migration entry stands in
	 * for it) and its count is frozen, so nothing touches it while the host waits for the
	 * process to copy it. 0 when the host did not, and the page stays where it is.
	 */
	unsigned long (*page_home)(unsigned long at, unsigned long space, unsigned long address);
	/*
	 * The piece of the kernel's memory at `at` (HOSTED_PIECE_SHIFT) holds pages of the process
	 * of the address space `space` alone, which only that process and the kernel map: the
	 * host counts it as that process's own while no other process was given it. With `space`
	 * 0 it does not any more.
	 */
	void (*piece_own)(unsigned long at, unsigned long space);
	/*
	 * Memory that a connection's two sides both map. link_share has the host map the `count`
	 * pieces of HOSTED_SHARE_PIECE bytes at the physical addresses in `pieces`, one after the
	 * other, for the program of the host that serves connection `link`. 0, or a negative error
	 * number: -EOPNOTSUPP for a program that runs elsewhere and maps nothing of the kernel's. The
	 * pieces are the host's from then on, until it lets go of them: link_shares_gone then puts
	 * `cookie`, as link_share was given it, among those it returns, up to `capacity`, and the
	 * kernel may free the pieces. The host sets HOSTED_IRQ_LINK when there are any.
	 */
	long (*link_share)(unsigned long link, const unsigned long *pieces, unsigned long count, unsigned long cookie);
	unsigned long (*link_shares_gone)(unsigned long *cookies, unsigned long capacity);
	/*
	 * The key of the writable disk `name` (hosted_disk_writable=), HOSTED_DISK_KEY bytes the host
	 * was given for it, put at `key`: 0, or -ENOENT for a disk the host has no key for. The host
	 * forgets the key once it gave it.
	 */
	long (*disk_key)(const char *name, unsigned long length, void *key);
	/*
	 * Where a processor that runs the kernel's own code with interrupts on goes when one waits
	 * for it (kernel/interrupt.S). The host turns its interrupts off, writes the flags and the
	 * address it was at below its stack pointer and its registers as a struct pt_regs below
	 * those, and has it go on at `entry` with the stack pointer at that record. From `on`, the
	 * processor takes interrupts again; `out`, `flags` and `ret` are its last three
	 * instructions. A processor at one of those is not given a second record. The kernel says
	 * it once, before it first takes interrupts.
	 *
	 * On ARM64 the host writes the address 16 bytes below the stack pointer and the record,
	 * with the condition flags in pstate, below that. `out` and `flags` are the same
	 * instruction, from which the address to go on at is still 16 bytes below the stack pointer;
	 * at `ret` it is in x15.
	 */
	void (*interrupt_entry)(unsigned long entry, unsigned long on, unsigned long out, unsigned long flags, unsigned long ret);
	/*
	 * The debug registers of the guest thread `thread`, as the HOSTED_DEBUG_WORDS words at
	 * `registers`: on x86-64 DR0 to DR3, the addresses of its four breakpoints, and DR7, which
	 * of them are on and what each watches; on ARM64 64 words, each breakpoint's value and
	 * control register (DBGBVR<n>_EL1, DBGBCR<n>_EL1) for sixteen, then each watchpoint's
	 * (DBGWVR<n>_EL1, DBGWCR<n>_EL1) for sixteen, in pairs, with those the processor does not
	 * have at 0. The thread has them from its next run on, wherever it runs, and
	 * a thread starts with none. Returns 0, with the thread as it was, when the thread is gone
	 * or its processor does not take the values.
	 */
	unsigned long (*guest_debug)(unsigned long thread, const unsigned long *registers);
	/*
	 * Whether a program of the host is there for the guest to connect to, as far as the host
	 * knows: link_presence says it of program `index`, counted as link_name counts, in a word
	 * whose bit 0 is set while the host takes the program as listening, and whose bits above
	 * count how often it went away. It goes away when a connection to it ends from its side or
	 * is not taken, and is there again when it says it listens again or takes a connection. A
	 * program that runs in this process is always there. link_presence_news takes which
	 * programs' word changed since it was last called: a bit for each by its place, the last
	 * bit for all from there on. The host sets HOSTED_IRQ_LINK when there are any.
	 */
	unsigned long (*link_presence)(unsigned long index);
	unsigned long (*link_presence_news)(void);
	/*
	 * Whether the host's kernel carries out some calls of guest processes itself, once this
	 * kernel checked what they use (a host whose kernel is Linux): 1, or 0 where every call of a
	 * guest process comes here. With 0 the kernel makes none of the pass_ calls below.
	 */
	unsigned long passes;
	/*
	 * The process of guest thread `thread` holds the host's file behind `open` (file_open) at its
	 * descriptor `fd` too, and the host's kernel carries out the calls on it that `rights`
	 * (HOSTED_PASS_*) name, from before the thread runs on. 0, or a negative error number, and
	 * then no call on the descriptor passes.
	 */
	long (*pass_file)(unsigned long thread, unsigned long fd, unsigned long open, unsigned long rights);
	/*
	 * The calls on descriptor `fd` of the process of address space `space` that the host's
	 * kernel carries out from now on: `rights` names them, 0 none. Rights taken away are gone
	 * before this returns, whatever the process's threads are doing.
	 */
	void (*pass_rights)(unsigned long space, unsigned long fd, unsigned long rights);
	/*
	 * The process of guest thread `thread` closes its descriptor `fd` on the host, before the
	 * thread runs on. Its rights were taken away first (pass_rights).
	 */
	void (*pass_close)(unsigned long thread, unsigned long fd);
	/*
	 * The device request `command` on descriptor `fd` of the process of address space `space`,
	 * which has HOSTED_PASS_IOCTL, passes from now on. 0 when the host keeps no more requests for
	 * the process, and the request goes on coming here.
	 */
	unsigned long (*pass_command)(unsigned long space, unsigned long fd, unsigned long command);
	/*
	 * Which calls that may pass the classic BPF program `program`, `length` instructions of 8
	 * bytes as a seccomp filter has them, does not let through whatever their arguments: a bit
	 * for each by its number, in HOSTED_NARROWED_WORDS words at `narrowed`. Returns 1 when that is
	 * all of them, or when the host cannot tell.
	 */
	unsigned long (*pass_judge)(const unsigned long *program, unsigned long length, unsigned long *narrowed);
	/*
	 * Guest thread `thread`, and with `all_threads` every thread of its process, sends the calls
	 * `narrowed` names (HOSTED_NARROWED_WORDS words, as pass_judge says them), and with `all` every
	 * call, to this kernel from before it runs on. A thread never sends fewer than it did.
	 */
	void (*pass_narrow)(unsigned long thread, const unsigned long *narrowed, unsigned long all, unsigned long all_threads);
	/*
	 * Where guest thread `thread`'s id is cleared when the thread ends (set_tid_address and
	 * CLONE_CHILD_CLEARTID), 0 for nowhere. The kernel clears it, and the host then wakes whoever
	 * waits on that word in its own futex queues.
	 */
	void (*guest_clear_tid)(unsigned long thread, unsigned long address);
	/*
	 * How many pages of its own the host has in each guest process, and in it for each thread, 0
	 * for none: where the host's kernel carries out some of a process's calls (passes), the code
	 * that hands its other calls here runs in the process itself, at its addresses. The kernel sets
	 * them aside in the process's memory map, gives the process nothing there, and shows them as
	 * [host] in /proc/<pid>/maps. The host keeps its own pages there whatever space_unmap names.
	 */
	unsigned long host_pages;
	unsigned long host_thread_pages;
	/*
	 * The host's pages of the process of address space `space` are at `address` from now on: in
	 * every program of the process, and in a space made by fork where its maker has them.
	 */
	void (*space_host)(unsigned long space, unsigned long address);
	/* The host's pages of guest thread `thread` are at `address`, from before it first runs. */
	void (*guest_host_pages)(unsigned long thread, unsigned long address);
	/*
	 * The memory of the host as the guest's programs have it: the host counts the memory of the
	 * kernel's process and of every guest process together. Writes, in bytes, all there is (less
	 * where the host's user set a limit), what is free, what a program could have and what they
	 * use, 4 words at `figures`. 1, or 0 when the host tells none and the kernel's own stand.
	 */
	unsigned long (*memory_figures)(unsigned long *figures);
	/*
	 * How long the guest's programs stalled for memory, as /proc/pressure/memory says it: up to
	 * `room` bytes at `to`. How many bytes.
	 */
	unsigned long (*pressure_read)(char *to, unsigned long room);
	/*
	 * Has the host tell when programs stalled for memory `stall` microseconds within a window of
	 * `window`, some of them or, with `full`, all at once. The watch's number, or a negative error
	 * number. The host sets HOSTED_IRQ_PRESSURE in the first processor's word when one fired.
	 */
	long (*pressure_watch)(unsigned long full, unsigned long stall, unsigned long window);
	void (*pressure_unwatch)(unsigned long watch);
	/*
	 * The watches that fired since the kernel last asked, as many as `capacity` at `watches`. How
	 * many; those left over come with the next call.
	 */
	unsigned long (*pressure_news)(unsigned long *watches, unsigned long capacity);
	/*
	 * The host's GPU render nodes that guest processes may use: the minor number of each, as many
	 * as `capacity` at `minors`. How many there are; none where the host's kernel does not carry
	 * out calls of guest processes.
	 */
	unsigned long (*device_find)(unsigned long *minors, unsigned long capacity);
	/*
	 * Opens the host's render node of minor number `minor` for a guest process. The host's number
	 * for the open file, below 2^31, or a negative error number.
	 */
	long (*device_open)(unsigned long minor);
	/* The host forgets its open file or shared object `object`. */
	void (*device_close)(unsigned long object);
	/*
	 * Carries out the device request `command` on the host's open file or shared object `object`,
	 * with its argument of `length` bytes at `argument`, which it reads and writes. A request that
	 * takes a descriptor has the host's number of an object at byte `taken` of the argument; one
	 * that makes a descriptor has the host's number of the object it made at byte `made` after
	 * it; each u64 max where the request has none. The request's result, or a negative error
	 * number.
	 */
	long (*device_command)(unsigned long object, unsigned long command, void *argument, unsigned long length, unsigned long taken, unsigned long made);
	/* As pass_file, for the host's open file or shared object `object`. */
	long (*pass_device)(unsigned long thread, unsigned long fd, unsigned long object, unsigned long rights);
	/*
	 * The process of guest thread `thread` maps `length` bytes of the host's open file or shared
	 * object `object` from `offset` at its `address`, shared, with `access` (HOSTED_ACCESS_*), as
	 * the host's kernel maps that file. The kernel maps no page of its own there. 0, or a negative
	 * error number.
	 */
	long (*device_map)(unsigned long thread, unsigned long address, unsigned long length, unsigned long object, unsigned long offset, unsigned long access);
	/* Moves the position in `object` as lseek. The new position, or a negative error number. */
	long (*device_seek)(unsigned long object, long offset, unsigned long whence);
	/*
	 * Which of `events` (POLLIN, POLLPRI, POLLOUT) `object` is ready for now. With `watch`, when it
	 * is ready for none, the host also tells once when it is: it sets HOSTED_IRQ_DEVICE in the
	 * first processor's word, and device_news says which.
	 */
	unsigned long (*device_ready)(unsigned long object, unsigned long events, unsigned long watch);
	/*
	 * The objects that became ready since the kernel last asked, as many as `capacity` at
	 * `objects`. How many; those left over come with the next call.
	 */
	unsigned long (*device_news)(unsigned long *objects, unsigned long capacity);
	/*
	 * What the host's processor is, for a kernel of ARM64: its 64 ID registers (op0 3, op1 0,
	 * CRn 0: MIDR_EL1, MPIDR_EL1, REVIDR_EL1, ID_AA64PFR0_EL1 and the rest), each at the place
	 * CRm * 8 + op2 of the words at `ids`, as the processor has them for a program of the host.
	 * What the host cannot learn of the processor, and a register it does not have, is 0.
	 * Returns how many it wrote: 64 on ARM64, 0 on x86-64, whose processor the kernel asks itself.
	 */
	unsigned long (*processor_ids)(unsigned long *ids);
	/*
	 * The kernel wrote the instructions in the `length` bytes at `at`, of its own memory: a
	 * processor runs them from now on, at that address or at another of the same memory, in the
	 * kernel's code or in a guest process's. On ARM64, whose processors do not see their own writes
	 * in the instructions they fetch, the host brings them in, as a program of the host does for
	 * code it wrote; on x86-64 there is nothing to do.
	 */
	void (*code_written)(unsigned long at, unsigned long length);
	/*
	 * The kernel's task `task` is about to wait for guest thread `thread`, which was let go
	 * (HOSTED_LEFT_AWAY). 1 when the thread has asked for something already, or is gone: the task
	 * runs it again at once. Otherwise the host keeps `task` until the thread asks, then sets
	 * HOSTED_IRQ_GUEST in the first processor's word and guests_woken gives `task` once: 0 when it
	 * keeps `task` from now on, 2 when it kept it already.
	 */
	unsigned long (*guest_wait)(unsigned long thread, unsigned long task);
	/*
	 * The kernel wants guest thread `thread`, which was let go, back before it asks by itself: the
	 * host takes it out of its code, or out of a call the host's kernel makes for it, and it asks.
	 */
	void (*guest_take)(unsigned long thread);
	/*
	 * The tasks whose threads asked since the kernel last called, as many as `capacity` at
	 * `tasks`. How many; those left over come with the next call.
	 */
	unsigned long (*guests_woken)(unsigned long *tasks, unsigned long capacity);
	/*
	 * The process of guest thread `thread` holds the host's open file or shared object `object`
	 * among its own descriptors, for a call device_start has the thread make with it. Its number
	 * there, or a negative error number. It is there until device_drop.
	 */
	long (*device_give)(unsigned long thread, unsigned long object);
	/*
	 * Guest thread `thread`, in a system call the kernel carries out, makes the call `number` with
	 * the 6 `arguments` on the host itself, where its argument points into the process's own
	 * memory. 1 when the thread is let go meanwhile: the kernel's task waits for it with guest_wait,
	 * as for a thread the run let go, then takes the result with device_called. 0 when
	 * device_called waits for it itself. A negative error number when the call was not made.
	 */
	long (*device_start)(unsigned long thread, unsigned long number, const unsigned long *arguments);
	/*
	 * What the call device_start had guest thread `thread` make returned, or a negative error
	 * number. Called once the thread asked.
	 */
	long (*device_called)(unsigned long thread);
	/* The process of guest thread `thread` closes its own descriptor `own`. */
	void (*device_drop)(unsigned long thread, unsigned long own);
	/*
	 * The fence that the host's kernel made at descriptor `fd` of the process of guest thread
	 * `thread`, in a call device_start had the thread make, as the host's object: its number, or a
	 * negative error number when it is no fence there. The process closes its descriptor of it.
	 */
	long (*device_fetch)(unsigned long thread, unsigned long fd);
	/*
	 * A new eventfd of the host's, as an object: a sync object signals it for an eventfd of the
	 * guest's. Its number, or a negative error number.
	 */
	long (*device_eventfd)(void);
	/*
	 * The device requests of the open render node `object` whose arguments may hold descriptors
	 * of fences (its driver's submissions), as many as `capacity` at `commands`. How many.
	 */
	unsigned long (*device_fenced)(unsigned long object, unsigned long *commands, unsigned long capacity);
	/*
	 * Where the request `command` on the open render node `object`, with its argument of `length`
	 * bytes at `argument`, holds descriptors of fences: at `spots`, 4 words, the byte of a
	 * descriptor it takes, the byte where it writes one it makes, and the byte of a pointer and the
	 * byte in what it points at where it writes that instead, each u64 max for none. 0 when it holds
	 * none, 1 when the request is made by the guest's process (its argument points into its
	 * memory), 2 when the kernel carries it out with device_command.
	 */
	unsigned long (*device_fences)(unsigned long object, unsigned long command, const void *argument, unsigned long length, unsigned long *spots);
	/*
	 * What the host says of the device behind its render node `minor`, as text of `capacity` bytes
	 * at most at `text`: a line "device <subsystem> <name>" for the device and each it is part of
	 * that a program reads, outermost first, and after each "attr <name> <value>" for its files and
	 * "event <KEY>=<value>" for its uevent. Its length, or a negative error number.
	 */
	long (*device_facts)(unsigned long minor, char *text, unsigned long capacity);
	/*
	 * The pointer authentication keys of guest thread `thread`, for a kernel of ARM64: the ten words
	 * at `keys` are each key low then high, in the order APIA, APIB, APDA, APDB and APGA, and
	 * `enabled` says which of the first four sign and authenticate pointers, a bit each in that
	 * order (PR_PAC_APIAKEY to PR_PAC_APDBKEY). The thread has them from its next run on. 1, or 0
	 * with the thread as it was when the thread is gone or its processor gives a guest thread no
	 * keys of its own; always 0 on x86-64.
	 */
	unsigned long (*guest_keys)(unsigned long thread, const unsigned long *keys, unsigned long enabled);
	/*
	 * The length in bytes of the SVE vector registers a guest thread's code has, for a kernel of
	 * ARM64: one length for every thread. 0 when a guest thread has no SVE, and on x86-64.
	 */
	unsigned long (*guest_vector_length)(void);
	/*
	 * The kernel's memory from byte `at`, `length` bytes of whole pieces of HOSTED_SHARE_PIECE,
	 * is not what it was any more: a program of the host that was given it keeps what is there,
	 * and nothing of the kernel's goes there again. The host has new memory there, zeros, once the
	 * kernel touches it again (memory_ready). Its contents are left as they are, for whoever holds
	 * them still. The kernel calls it before the pages go back to its allocator.
	 */
	void (*memory_retire)(unsigned long at, unsigned long length);
	/*
	 * Has the kernel's code in the `len` bytes of its memory from byte `at` be written as the rest of
	 * its memory is: code it frees once it has started, which runs no more. On a host that never lets
	 * memory be written and run at once, whole pages of the host's. 1, or 0 when the host could not.
	 */
	unsigned long (*code_free)(unsigned long at, unsigned long len);
	/*
	 * The guest's sockets that programs of the host connect to through this process. reach_path
	 * puts the path in the guest of socket `index`, counted from 0, at `path`, as much as
	 * `capacity` holds, and returns how many bytes it put; 0 when there is no such socket. reach_came
	 * takes the connections that came to them, up to `capacity`: each one's number in `links`, as
	 * link_open returns one, and its socket's index in `places`. Returns how many. Such a
	 * connection is HOSTED_LINK_MADE already, and what its program sent waits; the kernel connects
	 * it to the guest's socket and closes it with link_close. The host sets HOSTED_IRQ_LINK when
	 * there are any. Over one to a socket that keeps its messages apart, each message goes behind
	 * its length in four bytes, lowest byte first, both ways.
	 */
	unsigned long (*reach_path)(unsigned long index, char *path, unsigned long capacity);
	unsigned long (*reach_came)(unsigned long *links, unsigned long *places, unsigned long capacity);
	/*
	 * Whether a connection to the guest's socket `index`, counted as reach_path counts, drops
	 * messages for the host rather than hold the guest's program back: 1 when it does. Once the
	 * host has no room and the guest's socket has none either, the oldest message that waits goes,
	 * and before the next one the host is given a length whose top bit is set and whose other
	 * bits count the messages that went. 0 for one that drops nothing, and for one that is not
	 * there.
	 */
	unsigned long (*reach_drops)(unsigned long index);
};

#endif
