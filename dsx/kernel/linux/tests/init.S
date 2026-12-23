/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * The first program of a test kernel: a static x86-64 program with no library, as a guest's
 * own programs are. It takes signals in the five ways a program meets them, and checks each
 * time that the handler ran and that its own registers came back whole:
 *
 *   1. a signal it sends itself, taken on the way back from the call that sent it;
 *   2. a timer's signal that breaks off a call that waits, which then fails with EINTR;
 *   3. a timer's signal that arrives while its code runs and asks the kernel for nothing;
 *   4. a fault of its own code, handled on a stack for signals, with the handler reading
 *      what the fault was and sending the code on past it;
 *   5. a timer's signal that breaks off a call that waits, for a handler that asks for such
 *      calls to go on: the call is made again by the kernel and ends as if nothing came.
 *
 * Then it checks that the kernel runs its threads at the same time: 6. it starts a thread for
 * each processor the kernel has, and the threads pass a token round among themselves.
 *
 * Then it checks that the processor it sees is the host's own: 7. /proc/cpuinfo names a
 * processor for each one the kernel has, each under the name the program's own cpuid gives.
 *
 * Then it checks that what is typed reaches it: 8. it reads a line from its console, the one
 * the host process is given on its own input ("dsx").
 *
 * Then it checks the terminals a shell runs on: 9. it opens a pseudo terminal, writes a
 * line to its master end and reads it from the other.
 *
 * Then it checks what locks are made of: 10. a thread sleeps on a word until another wakes
 * it, threads on every processor change one word at once, half of the changes made by the
 * kernel, and the end of each thread is waited for, as a threads library joins one.
 *
 * Then it checks that a process can make another: 11. it forks, the child finds its maker's
 * registers and memory as they were, each changes the memory without the other seeing it, and
 * the program waits for the child's end and status.
 *
 * Then it checks what a debugger does: 12. it traces a child, reads and writes the child's
 * registers and memory while the child is stopped, has it run one instruction, and stops it
 * at a breakpoint it puts in the child's code.
 *
 * Then it checks two sockets: 13. what is written to one end of a pair is read from the other.
 *
 * Then it checks what the kernel tells of itself: 14. the functions the program's own task is
 * in, and an event of the kernel that the program turned on.
 *
 * Then it checks that a process is its last thread's: 15. a child starts a thread that has
 * not run yet when the child's first thread ends, and the new thread ends the child.
 *
 * Then it says what four things cost: 16. a system call that does next to nothing, a page of
 * memory that is mapped, written once and taken away again, a process that is made, ends and
 * is waited for, and one that runs this program from its file before it ends.
 *
 * Then it checks that a process finds its maker's memory without asking for each page: 17. a
 * child reads many pages the program wrote, finds what was written in each, takes far fewer
 * faults than there are pages, and says what one page cost.
 *
 * Then it checks a folder of the host: 18. it mounts the one the host process calls "shared",
 * finds a file there with its size and owner, reads it, is refused writing it, lists the
 * folder, finds no file that is not there, and says what looking at a file and reading it cost.
 * It mounts the folder again to be written, makes a file there, writes it, makes it shorter and
 * moves it to another folder over what was there, where the host finds it. It makes and removes
 * a folder, and says what a file that is made, written and removed costs. The time the host
 * gave a file just written is the time of day here as well.
 *
 * Then it checks that the host's files are memory: 19. it maps one, and what it, a process it
 * made and a write to the file put there each finds at once in the memory and in the file. A
 * mapping of its own changes without the file. The file goes to the disk and is cut to nothing
 * while it is mapped, also where the folder is mounted a second time, to be read only, and the
 * memory is the file again as it is by then. It maps a file of 40
 * MiB, writes a byte in each 64 KiB, and says what that costs.
 *
 * Then it checks that memory which holds no code is not run: 20. a child goes on in its data, and
 * ends with SIGSEGV.
 *
 * Then it checks a file whose disk is gone: 21. it maps one, asks for it to be lost, and waits
 * until it is. A child that reads a page of it and one that writes a page of its own of it end
 * with SIGBUS, and a call that has the kernel copy from the page or change a word of it fails.
 * The host process is run by the example `lose` for this; without it the file is not there, and
 * the check is passed over.
 *
 * Then it checks that it has every address a program of the host has: 22. it maps a page at the
 * lowest of them, one in the middle and one near the top, and runs code in each.
 *
 * Then it checks that nobody can foresee where a program's memory is: 23. it asks for the most
 * bits chosen at random that x86-64 has, and runs itself again and again, each time with its
 * stack and its first mapping far from where they were.
 *
 * Then it checks that a process can give up system calls: 24. a child sets a filter that fails
 * one call, allows another from one place only, and answers a third with SIGSYS, which ends it.
 *
 * Then it checks what programs wait with and share memory with: 25. a timer's file wakes it
 * through epoll, a child finds and changes what it wrote to a file that is memory, and memory it
 * says it does not need any more reads as zeros.
 *
 * Then it checks a disk that is a file of the host: 26. it mounts the file system on it, whose
 * files are to be the host's own pages, finds the right number at the start of each page of a
 * long file there, reads the file, writes to its own mapping of it without changing it, runs a
 * program from it, and says what a page and such a program cost. tests/disk.sh makes the disk.
 * A kernel that was given none passes over the check.
 *
 * Then it checks the Internet's protocols: 27. it turns the guest's own network device on, and
 * reads from a connection what it wrote to the other end, once at 127.0.0.1 and once at ::1.
 *
 * Then it checks the first files the host gave: 28. it finds one among its own, and says so.
 * Without them it passes over the check.
 *
 * Then it checks that a process that made another keeps its memory: 29. it writes a page the
 * child has not touched yet, and each finds its own bytes there.
 *
 * Then it checks a disk it may write: 30. it writes a word to one in two places, has them go to
 * the disk, says it has no use for the second one any more, and finds only the first in the host's
 * file. Then it writes 128 KiB to 2 MiB in one call each, every word its own place on the disk,
 * and finds each where it belongs in the host's file: the kernel holds such a write in one large
 * block of pages. Without such a disk it passes over the check.
 *
 * Then it checks what BPF's programs may do: 31. the kernel takes one that reads four bytes of a
 * packet at an address that is no multiple of four, as x86-64 and arm64 kernels do, and has made
 * it into the processor's code.
 *
 * Then it checks that the kernel's own work does not wait for a tick: 32. it puts many large
 * elements into a map of BPF's one after another, each of which the kernel takes from a small
 * store that such work fills up again.
 *
 * Then it checks probes in programs: 33. it asks for each instruction of a function of its own to
 * be counted, also one that has a fault, and for the function's return. The function does what it
 * does without probes and each is counted once, save one that a program of BPF's says no to. A
 * program on the disk is counted as it begins, and begins and ends as before.
 *
 * Then it checks whose time is counted: 34. some of it is the program's own code's.
 *
 * Then it checks connections to programs of the host: 35. one sends back what it is sent. The
 * program sends it much at once and has it all back, says what a word there and back costs,
 * and finds the connection ended when it ended it. Where the host gave no such program it
 * passes over the check.
 *
 * Then it checks pages that a program brings itself: 36. a page that is not there is waited for
 * until the program's handler of a signal brings it, and the kernel does not wait for one. The
 * program asks which of its pages were written since it last asked, and is told of those that it
 * wrote and that the kernel wrote for it, once. Pages of shared memory that it brings, one of
 * zeros and one that was there, are the ones that others see.
 *
 * Then it checks connections that leave the computer, where the host gave it the address of a
 * program that sends back what it is sent: 37. one is made, waited for or not, carries much at
 * once and one word, and ends in one direction and then the other. Where nobody takes a
 * connection the program hears so. Where the host gave the address of another computer, that one
 * answers. The host's networks are among the links and the IPv4 addresses the kernel tells of,
 * after its own, and each has a folder in /sys/class/net. It finds a connection and a socket for
 * datagrams among those the kernel tells of, and ends each as one program may another's: the
 * socket for datagrams then has no way out that it had. It sends the host's program an echo
 * request of ICMP as ping does, and the answer comes back. It also listens itself, and is told of who comes from elsewhere as of who comes from
 * within. Where the guest has a route of its own, the kernel goes by that and not by the host: one
 * that says there is no way there is the program's answer, and one over a device gives the socket
 * the address that the route names. A rule of its own that forbids a user every way is the answer
 * too, and the last rule, for everything that no route took, leaves the way to the host. A
 * program's VPN (TUN) carries what an app sends to the VPN app's file and its answer back, a
 * socket the VPN app protected goes to the host, and when the VPN ends its device is gone and the
 * way is the host's. It asks
 * for a name, in a datagram and in a stream, and the host's resolver answers, unless a program of
 * the guest answers names itself.
 * A program of its control group is shown all of that as packets: it finds each byte counted, and
 * when it says no, nothing goes and nothing comes. A connection to a program of the host that runs
 * in the kernel's own process, the sensors, has memory that both share: it reads as zeros, keeps
 * what is written, also after the connection is closed, and is made only once. Where the host has
 * no such program it passes over that.
 *
 * Then it checks memory that comes and goes: 38. again and again it maps a megabyte, shared and
 * then its own by turns, finds every page zeros, writes each, has the kernel free half of them,
 * finds that half zeros and the rest as written, and unmaps it all. Memory the kernel frees goes
 * back to the host, and what the program sees stays what it wrote.
 *
 * Then it checks the guest's data: 39. it mounts an ext4 from a third disk, and over it a file
 * system whose files hold their bytes in files of the host's folder. It adds a key and has a
 * folder encrypted with it. A file it wrote and synced the last time the kernel ran is there
 * with what it holds; the first time, it writes and syncs one, and the kernel ends without
 * unmounting anything. It writes 8 MiB to a file and reads them again, and the kernel has no
 * less free memory than before. A page it maps holds the file, and what it writes there is in
 * the file after it unmaps it. Mapped whole and read in order, the file is read from the host
 * many pages at a time: an eighth as many reads as pages at most, as /proc/self/mountstats
 * counts them. The host's file of that file holds none of what it wrote, only
 * cipher text. A file it removes leaves its host's file, empty, for the next file of the
 * number. tests/disk.sh makes the disk; a kernel that was given none passes over the check.
 *
 * Then it checks that the kernel's own code takes interrupts: 40. two threads on two processors
 * each have the kernel make the other pass a barrier, again and again, at the same time, so that
 * each waits in the kernel for the other while the other asks it for the same. Without a second
 * processor it passes over the check.
 *
 * Then it checks that the kernel's own code gives way: 41. on one processor, a thread has the
 * kernel fill a gigabyte with zeros while a thread of the highest priority sleeps two
 * milliseconds, and the sleeper runs before the filling ends.
 *
 * Then it checks what anyone may ask of a thread that waits: 42. a thread that nobody traces waits
 * on a word, and /proc says the call it waits in, the call's arguments, its stack pointer and the
 * instruction after the call.
 *
 * Then it checks what a sample says of a program: 43. a probe at the start of a function of its
 * own takes one of the registers it is asked for and of the top of the stack, and they are the
 * stack pointer, the instruction and a register as the function had them, and the address the
 * function returns to.
 *
 * Then it checks that the kernel describes its own types: 44. /sys/kernel/btf/vmlinux starts with
 * the header of BTF's format, read and mapped.
 *
 * Then it checks a child that shares its memory until it runs a program: 45. a child made by vfork
 * writes the program's memory and runs this program again, which ends at once, and the program
 * finds what the child wrote, the child's status, and says what such a child cost.
 *
 * Then it checks large folios of a process's memory: 46. an app's worth of memory is written as
 * the kernel starts, with every size of them off, and again with folios of 64 KiB, which are then
 * off again. With them the written pages are in large folios, and where processes have memory of
 * their own, none of those pages is in the kernel's memory either way. It says how much memory
 * the app's took each time, and where.
 *
 * Then it checks the processor's breakpoints, which a debugger sets through the debug registers
 * of the child it traces: 47. a watchpoint on a word stops the child right after it writes the
 * word, and DR6 says which breakpoint it was; 48. a breakpoint on an instruction stops the child
 * before it runs it, and once the child goes on, it runs the instruction and ends as it should.
 *
 * Then it checks a program of the host that starts again: 49. the program of the thirty-fifth
 * check, asked to, lets the connection go and makes its pipe anew. The device opened before says
 * that the program went away, and one opened after says when it listens again, where it is
 * reached. Nobody tries on a timer meanwhile. Where the host gave no such program it passes over
 * the check.
 *
 * Then it checks the host's memory pressure: 50. /proc/pressure/memory opens, says how long
 * programs stalled, and takes a trigger, which the host watches for; where the host tells no
 * pressure, the trigger is refused as not supported, and the check passes over the rest.
 *
 * Then it checks the host's GPU: 51. the first render node, where the host shows one, answers
 * which driver it is, through the host's kernel; where it shows none, the check passes over it.
 * 52. The node's device is on the bus the host says it is on, under /sys/dev/char.
 *
 * Then it checks that the kernel's timer goes off on time: 53. it sleeps a millisecond again and
 * again, says what one sleep took, and on average one takes less than two. A host whose waits
 * end on its own clock's tick (15.6 ms on Windows by default) would make each sleep that long.
 *
 * Then it writes one line and ends with status 7. A kernel that runs it has started a guest
 * process, given it memory, taken its system calls, entered handlers and returned from them,
 * and ended the process, and says so when it reports that its first program ended with that
 * status. Any other status names the check that failed; from the fortieth check on, which
 * reuse the first checks' statuses, a line says the check's number first. The line goes to the
 * console the kernel opened for the program, which the host process shows.
 */
#define SIGUSR1		10
#define SIGSEGV		11
#define SIGALRM		14
#define SA_SIGINFO	0x4
#define SA_RESTORER	0x04000000
#define SA_ONSTACK	0x08000000
#define SA_RESTART	0x10000000
#define EINTR		4
#define VALUE		0x1122334455667788
/* An address the program has nothing at. */
#define NOWHERE		0x10000000
/* In a handler's context: the saved rip, the fault's error code, its number, its address. */
#define CONTEXT_RIP	168
#define CONTEXT_ERR	192
#define CONTEXT_TRAPNO	200
#define CONTEXT_CR2	216
/* What a disk is asked to forget: where it begins, and how many bytes. */
#define BLKDISCARD	0x1277
/* The thirty-third check: what a kind of event asks for, and how it is given a BPF program. */
#define PERF_EVENT_OPEN	298
/* How many of its instructions have a probe. */
#define PROBES		18
#define EVENT_SIZE	72
/*
 * The fifty-third check: how many sleeps of a millisecond, and the nanoseconds one may take on
 * average, a millisecond late at most.
 */
#define SLEEPS		200
#define MOST_SLEEP	2000000
#define SET_BPF		0x40042408
#define BPF_PROBE	2
#define BPF_EVENT	5
#define PROBE_VALUE	0x5a6b7c8d
/* A page fault, and the error code of a write by user code to a page that is not there. */
#define PAGE_FAULT	14
#define WRITE_BY_USER	6
#define ALTERNATE_SIZE	16384
/* A thread of the same process, as a threads library makes one. */
#define CLONE_THREADS	0x50f00	/* VM, FS, FILES, SIGHAND, THREAD, SYSVSEM */
#define THREAD_STACK	4096
#define MOST_THREADS	64
/*
 * How many times the token goes round all the threads. A host with other work has some of them
 * wait for a processor of its own meanwhile, for a millisecond or so at each turn. Threads that
 * the kernel does not run at once need a time slice of it, ten times as long.
 */
#define ROUNDS		1000
/* The seconds the token may take. On a host with nothing else to do it is far less than one. */
#define AT_ONCE_SECONDS	10
/*
 * What each thread of the sixth check keeps of its turns, for the failure to say: what
 * getrusage says of the thread, then its turns, its longest wait for one in time stamp counts,
 * and the processor it ended on.
 */
#define RUSAGE_THREAD	1
#define RECORD		256
#define RECORD_TURNS	144
#define RECORD_LONGEST	152
#define RECORD_CPU	160
/* Where struct rusage has the time of user code and of the kernel, and both counts of switches. */
#define USAGE_USER	0
#define USAGE_KERNEL	16
#define USAGE_ASKED	128
#define USAGE_FORCED	136
/* The thirty-second check: how many elements the map gets, and the bytes of each. */
#define LARGE_ELEMENTS	64
#define LARGE_SIZE	4000
#define CLOCK_REALTIME	0
#define CLOCK_MONOTONIC	1
/* The seconds that may pass between a file's last change and a look at the clock. */
#define JUST_NOW	120
/* Room for all of /proc/cpuinfo. */
#define TEXT_SIZE	65536
#define HOSTED_LINK_CONNECT	0x48d0	/* asm/hosted_link.h */
/* The memory a connection shares with a program of the host, and a word to write there. */
#define SHARED_SIZE	(128 << 10)
#define SHARED_WORD	0x6465726168732121
#define EBUSY		16
/* The thirty-seventh check. */
#define AF_INET6	10
#define O_NONBLOCK	0x800
#define SO_ERROR	4
#define EISCONN		106
#define ECONNREFUSED	111
#define EINPROGRESS	115
#define O_RDWR		2
#define O_NOCTTY	0x100
/* Unlock a pseudo terminal's other end, and ask for its number. */
#define TIOCSPTLCK	0x40045431
#define TIOCGPTN	0x80045430
#define FUTEX_WAIT	0
#define FUTEX_WAKE	1
#define FUTEX_WAKE_OP	5
#define FUTEX_PRIVATE	128
/* For FUTEX_WAKE_OP: add 1 to the word. */
#define FUTEX_ADD_ONE	0x10001000
#define EAGAIN		11
/* As CLONE_THREADS, and the kernel keeps the thread's id in a word until the thread ends. */
#define CLONE_JOINABLE	(CLONE_THREADS | 0x300000)	/* PARENT_SETTID, CHILD_CLEARTID */
/* How many times each thread adds to the sum by itself, and as many through the kernel. */
#define ADDS		2000
/* The eleventh check: what the child ends with, and a control word no thread starts with. */
#define CHILD_STATUS	42
#define ROUND_DOWN	0x3f80
/* The twelfth check: what a debugger asks, and what it waits for. */
#define SIGSTOP		19
#define TRACEME		0
#define POKETEXT	4
#define POKEUSR		6
#define CONT		7
#define SINGLESTEP	9
#define GETREGS		12
#define SETREGS		13
#define GETFPREGS	14
#define SETFPREGS	15
#define STOPPED_BY_STOP	0x137f	/* SIGSTOP */
#define STOPPED_BY_TRAP	0x057f	/* SIGTRAP */
/* Where a debugger's registers have r12, the call's number and rip, and the first vector. */
#define REG_R12		24
#define REG_CALL	120
#define REG_RIP		128
/* The forty-seventh and forty-eighth checks: struct user's debug registers, and what DR7 says. */
#define PEEKUSR		3
#define DEBUGREG	848
#define DR(n)		(DEBUGREG + (n) * 8)
#define WATCH_WRITE_4	0x000d0001	/* breakpoint 0 on, for a write of 4 bytes */
#define BREAK_RUN_1	0x00000004	/* breakpoint 1 on, for an instruction */
#define WATCHED_STATUS	43
#define FP_XMM0		160
#define AF_UNIX		1
#define AF_NETLINK	16
#define SOCK_RAW	3
#define RTM_NEWLINK	16
#define RTM_NEWADDR	20
#define RTM_NEWROUTE	24
#define EHOSTUNREACH	113
#define ECONNABORTED	103
#define SOCK_DIAG_BY_FAMILY	20
#define SOCK_DESTROY	21
#define RTM_NEWRULE	32
#define RTM_DELRULE	33
#define FR_ACT_UNREACHABLE	7
#define FRA_PRIORITY	6
#define FRA_UID_RANGE	20
#define ENETUNREACH	101
#define EDESTADDRREQ	89
#define EEXIST		17
#define ENODEV		19
#define TUNSETIFF	0x400454ca
#define IFF_TUN		0x0001
#define IFF_NO_PI	0x1000
#define SIOCSIFADDR	0x8916
#define SOL_SOCKET	1
#define SO_MARK		36
#define FR_ACT_TO_TBL	1
#define FIB_RULE_INVERT	2
#define FRA_FWMARK	10
#define FRA_FWMASK	16
/* The table of a program's VPN, and the mark that protect() puts on the VPN app's own sockets. */
#define VPN_TABLE	50
#define PROTECTED	0x20000
#define NLMSG_ERROR	2
#define NLMSG_DONE	3
#define IFA_LOCAL	2
#define IP_ADD_MEMBERSHIP	35
#define HOSTS_NETWORKS	0x100000	/* the numbers above are those of the host's networks */
#define SIOCGIFNAME	0x8910
#define SIOCGIFCONF	0x8912
#define SIOCGIFFLAGS	0x8913
#define SIOCGIFADDR	0x8915
#define SIOCGIFINDEX	0x8933
#define SOCK_STREAM	1
#define SOCK_DGRAM	2
/* The fourteenth check: the fewest functions a task that reads its own stack is in. */
#define LEAST_DEPTH	4
/* The sixteenth check: how often each thing is done to say what one time costs. */
#define CALLS		20000
#define MAPPINGS	2000
#define PROCESSES	50
/* The one letter that tells this program it was run again. */
#define AGAIN		'='
/* And for saying where its memory is, to an open file of this number. */
#define PLACES		'?'
#define PLACES_FILE	100
#define PLACES_RUNS	8
#define PAGE		4096
/* The forty-sixth check's app: its memory, of which it writes the first half whole. */
#define APP_SIZE	(32 << 20)
#define APP_DENSE_PAGES	(APP_SIZE / 2 / PAGE)
/* What /proc/hosted_anon reads as: five words. */
#define ANON_SIZE	40
/* The seventeenth check: the pages a child inherits, and the most faults it may take. */
#define INHERITED	1024
#define MOST_FAULTS	(INHERITED / 4)
/* Where a process's own count of faults is in what getrusage writes. */
#define USAGE_FAULTS	64
#define USAGE_SIZE	144
#define READ_WRITE	3
/* The thirty-eighth check: how often memory comes and goes, and how much each time. */
#define CYCLES		64
#define CYCLE_PAGES	256
#define CYCLE_SIZE	(CYCLE_PAGES * PAGE)
/* The fortieth check: how often each thread has the kernel pass the barrier. */
#define MEMBARRIER			324
#define MEMBARRIER_PRIVATE_EXPEDITED	8
#define MEMBARRIER_REGISTER		16
#define BARRIERS			10000
/* The forty-first check: what the kernel fills, as many pieces of one mapping. */
#define FILL_PIECE	(1 << 20)
#define FILL_PIECES	1024
#define A_CHARACTER_DEVICE	0020666
#define ZERO_DEVICE	0x105		/* 1:5 */
#define SCHED_FIFO	1
/* The forty-third check's event, and its sample: the registers and the stack it holds. */
#define SAMPLE_EVENT_SIZE	96
#define SAMPLE_REGS_AND_STACK	0x3000	/* PERF_SAMPLE_REGS_USER, PERF_SAMPLE_STACK_USER */
#define SAMPLED_REGISTERS	0x400180	/* SP, IP and R14, by x86-64's numbers for them */
#define SAMPLE_STACK		64
#define SAMPLE_SIZE		(48 + SAMPLE_STACK + 8)
#define PERF_RECORD_SAMPLE	9
#define REGS_ABI_64		2
#define MMAP_DATA_HEAD		1024
/* The forty-fourth check: the start of BTF's header, its magic number and its version. */
#define BTF_MAGIC_AND_VERSION	0x0001eb9f	/* and no flags */
/* The eighteenth check: how often each thing is done, and where struct stat has what. */
#define LOOKS		500
#define O_DIRECTORY	0x10000
#define EPERM		1
#define ENOENT		2
#define EOPNOTSUPP	95
/* _IOWR('d', 0, struct drm_version), whose 64 bytes say the driver's numbers and names. */
#define DRM_IOCTL_VERSION	0xc0406400
#define EPIPE		32
#define EROFS		30
#define O_CREAT		0x40
#define O_TRUNC		0x200
#define O_APPEND	0x400
#define MS_RDONLY	1
#define MS_REMOUNT	32
#define STAT_MODE	24
#define STAT_UID	28
#define STAT_SIZE	48
#define STAT_CHANGED	88
#define STAT_ROOM	144
#define FILE_MODE	0100660
#define OWNER		1000
/* A word and a half: what is left of the file that is made. */
#define CUT		21
#define MAP_SHARED	0x1
#define MAP_PRIVATE	0x2
/* The nineteenth check's long file, how much of it the host shows at once, and its rounds. */
#define LONG		(40 << 20)
#define PIECE		(64 << 10)
#define LONG_ROUNDS	2
#define MAP_OWN		0x22		/* MAP_PRIVATE, MAP_ANONYMOUS */
/* The twenty-first check: what it maps, and how often it looks whether the file is lost. */
#define LOST		(6 * PIECE)
#define LOOKS_LOST	500
#define SIGBUS		7
#define EIO		5
#define EFAULT		14
/* The twenty-fourth check: the filter's answers, and the errors it gives. */
#define SIGSYS		31
#define SECCOMP_ALLOW	0x7fff0000
#define SECCOMP_ERRNO	0x00050000
#define SECCOMP_TRAP	0x00030000
#define SECCOMP_KILL	0x80000000
#define REFUSED		99
#define X86_64_CALLS	0xc000003e
/* The twenty-sixth check: the first disk there is, its long file, and a place in that. */
#define A_DISK		0060600
#define FIRST_DISK	0x10300		/* 259:0 */
#define SECOND_DISK	0x10301
/* The large writes of the thirtieth check: from the first length to the last, each twice the one
 * before, and each to the place that is as far into the disk as it is long. */
#define LARGE_FIRST	0x20000
#define LARGE_LAST	0x200000
#define ENXIO		6
/* The thirty-ninth check: the disk of the guest's data, its ioctls, and what it writes. */
#define META_DISK	0x10302		/* 259:2 */
#define DATA_EEXIST	17
#define ADD_KEY		0xc0506617	/* FS_IOC_ADD_ENCRYPTION_KEY */
#define SET_POLICY	0x800c6613	/* FS_IOC_SET_ENCRYPTION_POLICY */
#define DATA_PLAIN	0x4e49414c50585344	/* "DSXPLAIN" */
#define DATA_MARK	0x4b52414d4b52414d	/* "MARKMARK" */
#define DATA_CHUNKS	128
/* Where in this file the thirty-ninth check is, for what it says when it fails there. */
#define DATA_STEP	movl	$__LINE__, data_step(%rip)
#define DATA_KEPT_AT	5000
#define NUMBERS		(80 * PAGE)
#define IN_NUMBERS	217096
/*
 * The thirty-sixth check: what is asked of a userfaultfd, what it is asked for, and what
 * /proc/self/pagemap is asked.
 */
#define UFFDIO_API		0xc018aa3f
#define UFFDIO_REGISTER		0xc020aa00
#define UFFDIO_COPY		0xc028aa03
#define UFFDIO_ZEROPAGE		0xc020aa04
#define UFFDIO_WRITEPROTECT	0xc018aa06
#define UFFDIO_CONTINUE		0xc020aa07
#define UFFD_FEATURES		0x9420	/* MISSING_SHMEM, MINOR_SHMEM, _SHMEM and _ASYNC of WP */
#define MODE_MISSING		1
#define MODE_WP			2
#define MODE_MINOR		4
#define USER_MODE_ONLY		0x80001	/* and O_CLOEXEC */
#define PAGEMAP_SCAN		0xc0606610
#define SCAN_AND_PROTECT	3
#define IS_WRITTEN		2
#define BROUGHT			0x62726f74
/* The twenty-seventh check. */
#define AF_INET		2
#define AF_INET6	10
#define SIOCSIFFLAGS	0x8914

	.text
	.globl	_start
_start:
	/* Run again by its own sixteenth check: there is nothing to do but to end. */
	cmpq	$2, (%rsp)
	jne	1f
	movq	16(%rsp), %rax
	cmpb	$AGAIN, (%rax)
	jne	1f
	movl	$231, %eax		/* exit_group */
	movl	$7, %edi
	syscall
	ud2
1:
	/* Run again by its twenty-third check: it says where a new mapping and its stack are. */
	cmpq	$2, (%rsp)
	jne	1f
	movq	16(%rsp), %rax
	cmpb	$PLACES, (%rax)
	jne	1f
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$4096, %esi
	movl	$1, %edx		/* to read */
	movl	$0x22, %r10d		/* PRIVATE, ANONYMOUS */
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	movq	%rax, places(%rip)
	movq	%rsp, places + 8(%rip)
	movl	$1, %eax		/* write */
	movl	$PLACES_FILE, %edi
	leaq	places(%rip), %rsi
	movl	$16, %edx
	syscall
	movl	$7, %ebx
	jmp	failed
1:
	/* The handler, with the way back from it that x86-64 requires a program to name. */
	leaq	handler(%rip), %rax
	movq	%rax, action(%rip)
	movq	$(SA_SIGINFO | SA_RESTORER), action + 8(%rip)
	leaq	restorer(%rip), %rax
	movq	%rax, action + 16(%rip)
	movl	$SIGUSR1, %edi
	call	act
	movl	$21, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$SIGALRM, %edi
	call	act
	movl	$31, %ebx
	testq	%rax, %rax
	jnz	failed

	/* 1. A value in a vector register and one in a register a call keeps. */
	movabsq	$VALUE, %rax
	movq	%rax, %xmm0
	movq	%rax, %r12
	movl	$39, %eax		/* getpid */
	syscall
	movl	%eax, %edi
	movl	$62, %eax		/* kill */
	movl	$SIGUSR1, %esi
	syscall
	/* The handler has run by now: the signal is taken before kill returns. */
	movl	$22, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$23, %ebx
	cmpl	$SIGUSR1, seen(%rip)
	jne	failed
	movl	$24, %ebx
	call	whole
	jne	failed

	/* 2. The timer fires while the program sleeps: the sleep ends early, with EINTR. */
	movl	$0, seen(%rip)
	movabsq	$VALUE, %rax
	movq	%rax, %xmm0
	movq	%rax, %r12
	call	timer
	movl	$32, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$35, %eax		/* nanosleep */
	leaq	long_sleep(%rip), %rdi
	xorl	%esi, %esi
	syscall
	movl	$33, %ebx
	cmpq	$-EINTR, %rax
	jne	failed
	movl	$34, %ebx
	cmpl	$SIGALRM, seen(%rip)
	jne	failed
	movl	$35, %ebx
	call	whole
	jne	failed

	/* 3. The timer fires while the code runs: only the handler ends this loop. */
	movl	$0, seen(%rip)
	movabsq	$VALUE, %rax
	movq	%rax, %xmm0
	movq	%rax, %r12
	call	timer
	movl	$41, %ebx
	testq	%rax, %rax
	jnz	failed
1:	pause
	cmpl	$SIGALRM, seen(%rip)
	jne	1b
	movl	$42, %ebx
	call	whole
	jne	failed

	/* 4. A write to nowhere, handled on a stack of its own. */
	leaq	alternate(%rip), %rax
	movq	%rax, stack(%rip)
	movq	$0, stack + 8(%rip)
	movq	$ALTERNATE_SIZE, stack + 16(%rip)
	movl	$131, %eax		/* sigaltstack */
	leaq	stack(%rip), %rdi
	xorl	%esi, %esi
	syscall
	movl	$51, %ebx
	testq	%rax, %rax
	jnz	failed
	leaq	fault_handler(%rip), %rax
	movq	%rax, action(%rip)
	movq	$(SA_SIGINFO | SA_RESTORER | SA_ONSTACK), action + 8(%rip)
	leaq	fault_after(%rip), %rax
	movq	%rax, fault_goes_on(%rip)
	movl	$SIGSEGV, %edi
	call	act
	movl	$52, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$0, seen(%rip)
	movabsq	$VALUE, %rax
	movq	%rax, %xmm0
	movq	%rax, %r12
	movl	$NOWHERE, %ecx
fault_at:
	movq	%rax, (%rcx)
fault_after:
	movl	$53, %ebx
	cmpl	$SIGSEGV, seen(%rip)
	jne	failed
	movl	$54, %ebx
	call	whole
	jne	failed

	/*
	 * 5. The timer fires while the program waits to read a pipe nothing was written to.
	 * The handler writes the byte, and the read, made again, returns it: had the kernel
	 * not made the call again, the read would have failed with EINTR.
	 */
	movl	$293, %eax		/* pipe2 */
	leaq	pipe(%rip), %rdi
	xorl	%esi, %esi
	syscall
	movl	$61, %ebx
	testq	%rax, %rax
	jnz	failed
	leaq	pipe_handler(%rip), %rax
	movq	%rax, action(%rip)
	movq	$(SA_SIGINFO | SA_RESTORER | SA_RESTART), action + 8(%rip)
	movl	$SIGALRM, %edi
	call	act
	movl	$62, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$0, seen(%rip)
	movabsq	$VALUE, %rax
	movq	%rax, %xmm0
	movq	%rax, %r12
	call	timer
	movl	$63, %ebx
	testq	%rax, %rax
	jnz	failed
	xorl	%eax, %eax		/* read */
	movl	pipe(%rip), %edi
	leaq	byte(%rip), %rsi
	movl	$1, %edx
	syscall
	movl	$64, %ebx
	cmpq	$1, %rax
	jne	failed
	movl	$65, %ebx
	cmpb	$'x', byte(%rip)
	jne	failed
	movl	$66, %ebx
	cmpl	$SIGALRM, seen(%rip)
	jne	failed
	movl	$67, %ebx
	call	whole
	jne	failed

	/*
	 * 6. A thread for every processor, this one included, all running at once. A token goes
	 * round them ROUNDS times, and each waits for its turn in a loop that asks the kernel for
	 * nothing. Threads that run at the same time pass it on at once. Threads that took turns
	 * on fewer processors would pass it only when the kernel's timer moved them, once per
	 * time slice, and would take far longer.
	 */
	movl	$204, %eax		/* sched_getaffinity */
	xorl	%edi, %edi
	movl	$8, %esi
	leaq	cpus(%rip), %rdx
	syscall
	movl	$71, %ebx
	testq	%rax, %rax
	jle	failed
	popcntq	cpus(%rip), %rax
	movq	%rax, threads(%rip)
	movl	$228, %eax		/* clock_gettime */
	movl	$CLOCK_MONOTONIC, %edi
	leaq	began(%rip), %rsi
	syscall
	rdtsc
	shlq	$32, %rdx
	orq	%rdx, %rax
	movq	%rax, began_count(%rip)
	movl	$1, %r13d		/* the next thread's number; this one is 0 */
2:	cmpq	threads(%rip), %r13
	jae	3f
	/*
	 * Thread n's stack is the nth of the stacks, and it starts with n in r13 too. The kernel
	 * keeps its id in the nth word of turn_ids until it ends, for a failure to wait for it.
	 */
	movl	$56, %eax		/* clone */
	movl	$CLONE_JOINABLE, %edi
	imulq	$THREAD_STACK, %r13, %rsi
	leaq	stacks(%rip), %rcx
	addq	%rcx, %rsi
	leaq	turn_ids(%rip), %rdx
	leaq	(%rdx, %r13, 4), %rdx
	movq	%rdx, %r10
	xorl	%r8d, %r8d
	syscall
	testq	%rax, %rax
	jz	thread
	movl	$72, %ebx
	js	failed
	incq	%r13
	jmp	2b
3:	xorl	%r13d, %r13d
	call	turns
	movl	$228, %eax		/* clock_gettime */
	movl	$CLOCK_MONOTONIC, %edi
	leaq	ended(%rip), %rsi
	syscall
	rdtsc
	shlq	$32, %rdx
	orq	%rdx, %rax
	movq	%rax, ended_count(%rip)
	call	keep_turns
	movq	ended(%rip), %rax
	subq	began(%rip), %rax
	cmpq	$AT_ONCE_SECONDS, %rax
	jge	not_at_once

	/*
	 * 7. /proc/cpuinfo, read whole: one processor line for each thread of the sixth check, and
	 * as many times the name cpuid gives, without the spaces around it.
	 */
	movl	$165, %eax		/* mount */
	leaq	proc_name(%rip), %rdi
	leaq	proc_dir(%rip), %rsi
	leaq	proc_name(%rip), %rdx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	syscall
	movl	$81, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$2, %eax		/* open, to read */
	leaq	cpuinfo_path(%rip), %rdi
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	movl	$82, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r14
	xorl	%r15d, %r15d		/* the bytes read so far */
4:	xorl	%eax, %eax		/* read */
	movq	%r14, %rdi
	leaq	text(%rip), %rsi
	addq	%r15, %rsi
	movl	$TEXT_SIZE, %edx
	subq	%r15, %rdx
	syscall
	movl	$83, %ebx
	testq	%rax, %rax
	js	failed
	jz	5f
	addq	%rax, %r15
	movl	$84, %ebx
	cmpq	$TEXT_SIZE, %r15
	jae	failed
	jmp	4b
5:	leaq	processor_line(%rip), %rsi
	movl	$(processor_line_end - processor_line), %edx
	call	count
	movl	$85, %ebx
	cmpq	threads(%rip), %rax
	jne	failed
	/* The name: leaves 0x80000002 to 0x80000004, 16 bytes each. */
	leaq	brand(%rip), %rdi
	movl	$0x80000002, %esi
6:	movl	%esi, %eax
	xorl	%ecx, %ecx
	cpuid
	movl	%eax, (%rdi)
	movl	%ebx, 4(%rdi)
	movl	%ecx, 8(%rdi)
	movl	%edx, 12(%rdi)
	addq	$16, %rdi
	incl	%esi
	cmpl	$0x80000005, %esi
	jb	6b
	/* Without the spaces before it, and the spaces and the end's zeros after it. */
	leaq	brand(%rip), %rsi
7:	cmpb	$' ', (%rsi)
	jne	8f
	incq	%rsi
	jmp	7b
8:	leaq	brand + 48(%rip), %rdx
9:	cmpq	%rsi, %rdx
	jbe	10f
	movzbl	-1(%rdx), %eax
	testl	%eax, %eax
	jz	11f
	cmpl	$' ', %eax
	jne	10f
11:	decq	%rdx
	jmp	9b
10:	subq	%rsi, %rdx
	movl	$86, %ebx
	jz	failed
	call	count
	movl	$87, %ebx
	cmpq	threads(%rip), %rax
	jne	failed

	/*
	 * 8. The line typed for the console: the host process passes what it is given on its
	 * input to the kernel, and the console hands the program the line.
	 */
	xorl	%eax, %eax		/* read */
	xorl	%edi, %edi
	leaq	typed(%rip), %rsi
	movl	$16, %edx
	syscall
	movl	$91, %ebx
	cmpq	$(expected_end - expected), %rax
	jne	failed
	movl	typed(%rip), %eax
	movl	$92, %ebx
	cmpl	expected(%rip), %eax
	jne	failed

	/*
	 * 9. A pseudo terminal: mount /dev/pts, open its master end, unlock the other end and
	 * open it by its number, write a line to the master and read it from the other end.
	 */
	movl	$165, %eax		/* mount */
	leaq	devpts_name(%rip), %rdi
	leaq	pts_dir(%rip), %rsi
	leaq	devpts_name(%rip), %rdx
	xorl	%r10d, %r10d
	leaq	devpts_options(%rip), %r8
	syscall
	movl	$101, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$2, %eax		/* open */
	leaq	ptmx_path(%rip), %rdi
	movl	$(O_RDWR | O_NOCTTY), %esi
	xorl	%edx, %edx
	syscall
	movl	$102, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r14		/* the master end */
	movl	$16, %eax		/* ioctl */
	movq	%r14, %rdi
	movl	$TIOCSPTLCK, %esi
	leaq	unlocked(%rip), %rdx
	syscall
	movl	$103, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$16, %eax		/* ioctl */
	movq	%r14, %rdi
	movl	$TIOCGPTN, %esi
	leaq	pty_number(%rip), %rdx
	syscall
	movl	$104, %ebx
	testq	%rax, %rax
	jnz	failed
	/* The first pseudo terminal is number 0, /dev/pts/0. */
	movl	$105, %ebx
	cmpl	$0, pty_number(%rip)
	jne	failed
	movl	$2, %eax		/* open */
	leaq	pts0_path(%rip), %rdi
	movl	$(O_RDWR | O_NOCTTY), %esi
	xorl	%edx, %edx
	syscall
	movl	$106, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r15		/* the other end */
	movl	$1, %eax		/* write */
	movq	%r14, %rdi
	leaq	pty_line(%rip), %rsi
	movl	$(pty_line_end - pty_line), %edx
	syscall
	movl	$107, %ebx
	cmpq	$(pty_line_end - pty_line), %rax
	jne	failed
	xorl	%eax, %eax		/* read */
	movq	%r15, %rdi
	leaq	typed(%rip), %rsi
	movl	$16, %edx
	syscall
	movl	$108, %ebx
	cmpq	$(pty_line_end - pty_line), %rax
	jne	failed
	movl	typed(%rip), %eax
	movl	$109, %ebx
	cmpl	pty_line(%rip), %eax
	jne	failed

	/*
	 * 10. A wait for a word that has changed already is refused. Then a thread for every
	 * processor, two at least, this one included. The first one started sleeps on the gate,
	 * which holds 0 throughout, so only a wake that finds it asleep lets it on. All of them
	 * add to the sum at once. The kernel clears a thread's id and wakes whoever waits for
	 * that when the thread ends.
	 */
	movl	$202, %eax		/* futex */
	leaq	gate(%rip), %rdi
	movl	$(FUTEX_WAIT | FUTEX_PRIVATE), %esi
	movl	$1, %edx
	xorl	%r10d, %r10d
	syscall
	movl	$111, %ebx
	cmpq	$-EAGAIN, %rax
	jne	failed
	movq	threads(%rip), %r12
	cmpq	$2, %r12
	jae	1f
	movl	$2, %r12d
1:	movl	$1, %r13d		/* the next thread's number; this one is 0 */
2:	cmpq	%r12, %r13
	jae	3f
	movl	$56, %eax		/* clone */
	movl	$CLONE_JOINABLE, %edi
	imulq	$THREAD_STACK, %r13, %rsi
	leaq	adder_stacks(%rip), %rcx
	addq	%rcx, %rsi
	leaq	ids(%rip), %rdx
	leaq	(%rdx, %r13, 4), %rdx
	movq	%rdx, %r10
	xorl	%r8d, %r8d
	syscall
	testq	%rax, %rax
	jz	adder
	movl	$112, %ebx
	js	failed
	incq	%r13
	jmp	2b
3:	movl	$202, %eax		/* futex */
	leaq	gate(%rip), %rdi
	movl	$(FUTEX_WAKE | FUTEX_PRIVATE), %esi
	movl	$1, %edx
	syscall
	movl	$113, %ebx
	testq	%rax, %rax
	js	failed
	jnz	4f
	movl	$24, %eax		/* sched_yield: it does not sleep yet */
	syscall
	jmp	3b
4:	call	adds
	movl	$1, %r13d
5:	cmpq	%r12, %r13
	jae	7f
6:	leaq	ids(%rip), %rdi
	leaq	(%rdi, %r13, 4), %rdi
	movl	(%rdi), %edx
	testl	%edx, %edx
	jz	8f
	movl	$202, %eax		/* futex */
	movl	$FUTEX_WAIT, %esi	/* the kernel's wake at a thread's end is not private */
	xorl	%r10d, %r10d
	syscall
	movl	$115, %ebx
	testq	%rax, %rax
	jz	6b
	cmpq	$-EAGAIN, %rax
	je	6b
	jmp	failed
8:	incq	%r13
	jmp	5b
7:	imulq	$(2 * ADDS), %r12, %rcx
	movl	$117, %ebx
	cmpl	%ecx, sum(%rip)
	jne	failed

	/*
	 * 11. The child waits at a pipe until the program has changed the word both had when
	 * it was made, so it can only find the old value in memory of its own.
	 */
	movl	$22, %eax		/* pipe */
	leaq	family(%rip), %rdi
	syscall
	movl	$121, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$1, own(%rip)
	ldmxcsr	round_down(%rip)
	movabsq	$VALUE, %rax
	movq	%rax, %xmm0
	movq	%rax, %r12
	movl	$57, %eax		/* fork */
	syscall
	testq	%rax, %rax
	jz	child
	movl	$122, %ebx
	js	failed
	movq	%rax, %r14
	movl	$2, own(%rip)
	movl	$1, %eax		/* write */
	movl	family + 4(%rip), %edi
	leaq	line(%rip), %rsi
	movl	$1, %edx
	syscall
	movl	$123, %ebx
	cmpq	$1, %rax
	jne	failed
	movl	$61, %eax		/* wait4 */
	movq	%r14, %rdi
	leaq	child_status(%rip), %rsi
	xorl	%edx, %edx
	xorl	%r10d, %r10d
	syscall
	movl	$124, %ebx
	cmpq	%r14, %rax
	jne	failed
	/* A check of the child's that failed is the program's status too. */
	movl	child_status(%rip), %ebx
	cmpl	$(CHILD_STATUS << 8), %ebx
	je	1f
	shrl	$8, %ebx
	jnz	failed
	movl	$125, %ebx
	jmp	failed
1:	movl	$126, %ebx
	cmpl	$2, own(%rip)
	jne	failed

	/* 12. The child stops itself, in the call that sends it the signal. */
	movabsq	$VALUE, %rax
	movq	%rax, %xmm0
	movq	%rax, %r12
	movl	$57, %eax		/* fork */
	syscall
	testq	%rax, %rax
	jz	tracee
	movl	$141, %ebx
	js	failed
	movq	%rax, %r14
	call	await
	movl	$142, %ebx
	cmpl	$STOPPED_BY_STOP, %eax
	jne	failed
	call	look
	movl	$143, %ebx
	jnz	failed
	movl	$144, %ebx
	cmpq	$62, seen_regs + REG_CALL(%rip)
	jne	failed
	movl	$145, %ebx
	movabsq	$VALUE, %rax
	cmpq	%rax, seen_regs + REG_R12(%rip)
	jne	failed
	movl	$GETFPREGS, %edi
	leaq	seen_fp(%rip), %r10
	call	ask
	movl	$146, %ebx
	jnz	failed
	movl	$147, %ebx
	movabsq	$VALUE, %rax
	cmpq	%rax, seen_fp + FP_XMM0(%rip)
	jne	failed
	/* One instruction: the one behind the call. */
	movl	$SINGLESTEP, %edi
	xorl	%r10d, %r10d
	call	ask
	movl	$148, %ebx
	jnz	failed
	call	await
	movl	$149, %ebx
	cmpl	$STOPPED_BY_TRAP, %eax
	jne	failed
	call	look
	movl	$150, %ebx
	leaq	stepped(%rip), %rax
	cmpq	%rax, seen_regs + REG_RIP(%rip)
	jne	failed
	movl	$151, %ebx
	cmpq	$1, seen_regs + REG_R12(%rip)
	jne	failed
	/* A breakpoint over the next instruction but one, and another value in r12. */
	movq	break_at(%rip), %r10
	movb	$0xcc, %r10b
	movl	$POKETEXT, %edi
	leaq	break_at(%rip), %rdx
	call	ask
	movl	$152, %ebx
	jnz	failed
	movq	$2, seen_regs + REG_R12(%rip)
	movl	$SETREGS, %edi
	leaq	seen_regs(%rip), %r10
	call	ask
	movl	$153, %ebx
	jnz	failed
	movl	$CONT, %edi
	xorl	%r10d, %r10d
	call	ask
	movl	$154, %ebx
	jnz	failed
	call	await
	movl	$155, %ebx
	cmpl	$STOPPED_BY_TRAP, %eax
	jne	failed
	call	look
	movl	$156, %ebx
	leaq	break_at + 1(%rip), %rax
	cmpq	%rax, seen_regs + REG_RIP(%rip)
	jne	failed
	movl	$157, %ebx
	cmpq	$2, seen_regs + REG_R12(%rip)
	jne	failed
	/* The child ends with the sum of these two. */
	movq	$2, seen_fp + FP_XMM0(%rip)
	movl	$SETFPREGS, %edi
	leaq	seen_fp(%rip), %r10
	call	ask
	movl	$158, %ebx
	jnz	failed
	movl	$POKEUSR, %edi
	movl	$REG_R12, %edx
	movl	$(CHILD_STATUS - 2), %r10d
	call	ask
	movl	$159, %ebx
	jnz	failed
	movl	$CONT, %edi
	xorl	%r10d, %r10d
	call	ask
	movl	$160, %ebx
	jnz	failed
	call	await
	movl	$161, %ebx
	cmpl	$(CHILD_STATUS << 8), %eax
	jne	failed

	/* 13. A line through a pair of sockets. */
	movl	$53, %eax		/* socketpair */
	movl	$AF_UNIX, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	leaq	family(%rip), %r10
	syscall
	movl	$181, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$1, %eax		/* write */
	movl	family(%rip), %edi
	leaq	pty_line(%rip), %rsi
	movl	$(pty_line_end - pty_line), %edx
	syscall
	movl	$182, %ebx
	cmpq	$(pty_line_end - pty_line), %rax
	jne	failed
	movl	$0, typed(%rip)
	xorl	%eax, %eax		/* read */
	movl	family + 4(%rip), %edi
	leaq	typed(%rip), %rsi
	movl	$16, %edx
	syscall
	movl	$183, %ebx
	cmpq	$(pty_line_end - pty_line), %rax
	jne	failed
	movl	typed(%rip), %eax
	movl	$184, %ebx
	cmpl	pty_line(%rip), %eax
	jne	failed

	/* 14. One line for each function between this program and the read itself. */
	leaq	stack_path(%rip), %rdi
	call	read_whole
	movl	$191, %ebx
	js	failed
	leaq	stack_entry(%rip), %rsi
	movl	$(stack_entry_end - stack_entry), %edx
	call	count
	movl	$192, %ebx
	cmpq	$LEAST_DEPTH, %rax
	jb	failed
	/* The event of a processor going from one task to another, which a sleep makes happen. */
	movl	$83, %eax		/* mkdir */
	leaq	tracing_dir(%rip), %rdi
	movl	$0700, %esi
	syscall
	movl	$165, %eax		/* mount */
	leaq	tracefs_name(%rip), %rdi
	leaq	tracing_dir(%rip), %rsi
	leaq	tracefs_name(%rip), %rdx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	syscall
	movl	$193, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$2, %eax		/* open */
	leaq	event_path(%rip), %rdi
	movl	$O_RDWR, %esi
	xorl	%edx, %edx
	syscall
	movl	$194, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r14
	movl	$1, %eax		/* write */
	movq	%r14, %rdi
	leaq	event_on(%rip), %rsi
	movl	$1, %edx
	syscall
	movl	$195, %ebx
	cmpq	$1, %rax
	jne	failed
	movl	$35, %eax		/* nanosleep */
	leaq	short_sleep(%rip), %rdi
	xorl	%esi, %esi
	syscall
	movl	$1, %eax		/* write */
	movq	%r14, %rdi
	leaq	event_off(%rip), %rsi
	movl	$1, %edx
	syscall
	movl	$196, %ebx
	cmpq	$1, %rax
	jne	failed
	leaq	trace_path(%rip), %rdi
	call	read_whole
	movl	$197, %ebx
	js	failed
	leaq	event_name(%rip), %rsi
	movl	$(event_name_end - event_name), %edx
	call	count
	movl	$198, %ebx
	testq	%rax, %rax
	jz	failed

	/* 15. A few times, as the two threads might still run in the other order. */
	movl	$4, %r12d
1:	movl	$57, %eax		/* fork */
	syscall
	movl	$201, %ebx
	testq	%rax, %rax
	js	failed
	jz	leaver
	movq	%rax, %r14
	movl	$0, child_status(%rip)
	call	await
	movl	$202, %ebx
	cmpl	$0x700, %eax
	jne	failed
	decl	%r12d
	jnz	1b

	/* 16. */
	leaq	began(%rip), %rsi
	call	now
	movl	$CALLS, %r12d
1:	movl	$110, %eax		/* getppid */
	syscall
	decl	%r12d
	jnz	1b
	movl	$CALLS, %ecx
	leaq	call_cost(%rip), %rsi
	movl	$(call_cost_end - call_cost), %edx
	leaq	call_digits_end(%rip), %rdi
	call	say_cost
	leaq	began(%rip), %rsi
	call	now
	movl	$MAPPINGS, %r12d
2:	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$PAGE, %esi
	movl	$READ_WRITE, %edx
	movl	$MAP_OWN, %r10d
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$211, %ebx
	testq	%rax, %rax
	js	failed
	movl	$212, %ebx
	cmpq	$0, (%rax)
	jne	failed
	movq	%rax, (%rax)
	movq	%rax, %rdi
	movl	$11, %eax		/* munmap */
	movl	$PAGE, %esi
	syscall
	movl	$213, %ebx
	testq	%rax, %rax
	jnz	failed
	decl	%r12d
	jnz	2b
	movl	$MAPPINGS, %ecx
	leaq	page_cost(%rip), %rsi
	movl	$(page_cost_end - page_cost), %edx
	leaq	page_digits_end(%rip), %rdi
	call	say_cost
	leaq	began(%rip), %rsi
	call	now
	movl	$PROCESSES, %r12d
3:	movl	$57, %eax		/* fork */
	syscall
	movl	$214, %ebx
	testq	%rax, %rax
	js	failed
	jnz	4f
	movl	$231, %eax		/* exit_group */
	movl	$7, %edi
	syscall
	ud2
4:	movq	%rax, %r14
	movl	$0, child_status(%rip)
	call	await
	movl	$215, %ebx
	cmpl	$0x700, %eax
	jne	failed
	decl	%r12d
	jnz	3b
	movl	$PROCESSES, %ecx
	leaq	fork_cost(%rip), %rsi
	movl	$(fork_cost_end - fork_cost), %edx
	leaq	fork_digits_end(%rip), %rdi
	call	say_cost
	leaq	began(%rip), %rsi
	call	now
	movl	$PROCESSES, %r12d
	leaq	own_path(%rip), %rax
	movq	%rax, own_arguments(%rip)
	leaq	again(%rip), %rax
	movq	%rax, own_arguments + 8(%rip)
5:	movl	$57, %eax		/* fork */
	syscall
	movl	$216, %ebx
	testq	%rax, %rax
	js	failed
	jnz	6f
	movl	$59, %eax		/* execve */
	leaq	own_path(%rip), %rdi
	leaq	own_arguments(%rip), %rsi
	xorl	%edx, %edx
	syscall
	movl	$217, %ebx
	jmp	failed
6:	movq	%rax, %r14
	movl	$0, child_status(%rip)
	call	await
	movl	$218, %ebx
	cmpl	$0x700, %eax
	jne	failed
	decl	%r12d
	jnz	5b
	movl	$PROCESSES, %ecx
	leaq	exec_cost(%rip), %rsi
	movl	$(exec_cost_end - exec_cost), %edx
	leaq	exec_digits_end(%rip), %rdi
	call	say_cost

	/* 17. Each page holds its number, counted down to 1. */
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$(INHERITED * PAGE), %esi
	movl	$READ_WRITE, %edx
	movl	$MAP_OWN, %r10d
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$221, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r13
	movl	$INHERITED, %ecx
1:	movq	%rcx, (%rax)
	addq	$PAGE, %rax
	decl	%ecx
	jnz	1b
	movl	$57, %eax		/* fork */
	syscall
	movl	$222, %ebx
	testq	%rax, %rax
	js	failed
	jz	heir
	movq	%rax, %r14
	movl	$0, child_status(%rip)
	call	await
	movl	%eax, %ebx
	shrl	$8, %ebx		/* a child that failed says where */
	cmpl	$0x700, %eax
	jne	failed
	/* What the child changed is its own. */
	movl	$223, %ebx
	cmpq	$INHERITED, (%r13)
	jne	failed

	/* 18. */
	movl	$165, %eax		/* mount */
	leaq	shared_name(%rip), %rdi
	leaq	shared_dir(%rip), %rsi
	leaq	shared_type(%rip), %rdx
	movl	$MS_RDONLY, %r10d
	leaq	shared_options(%rip), %r8
	syscall
	movl	$231, %ebx
	testq	%rax, %rax
	jnz	failed
	call	look_at_word
	movl	$232, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$233, %ebx
	cmpq	$(word_end - word), about_file + STAT_SIZE(%rip)
	jne	failed
	cmpl	$OWNER, about_file + STAT_UID(%rip)
	jne	failed
	cmpl	$FILE_MODE, about_file + STAT_MODE(%rip)
	jne	failed
	leaq	word_path(%rip), %rdi
	call	read_whole
	movl	$234, %ebx
	js	failed
	movl	$235, %ebx
	cmpq	$(word_end - word), %r15
	jne	failed
	leaq	word(%rip), %rsi
	movl	$(word_end - word), %edx
	call	count
	movl	$236, %ebx
	cmpq	$1, %rax
	jne	failed
	movl	$2, %eax		/* open, to write */
	leaq	word_path(%rip), %rdi
	movl	$O_RDWR, %esi
	syscall
	movl	$237, %ebx
	cmpq	$-EROFS, %rax
	jne	failed
	movl	$2, %eax		/* open */
	leaq	absent_path(%rip), %rdi
	xorl	%esi, %esi
	syscall
	movl	$238, %ebx
	cmpq	$-ENOENT, %rax
	jne	failed
	/* The folder's names: both are there, once each. */
	movl	$2, %eax		/* open */
	leaq	shared_dir(%rip), %rdi
	movl	$O_DIRECTORY, %esi
	syscall
	movl	$239, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r14
	movl	$217, %eax		/* getdents64 */
	movq	%r14, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	syscall
	movl	$240, %ebx
	testq	%rax, %rax
	jle	failed
	movq	%rax, %r15
	leaq	word_name(%rip), %rsi
	movl	$(word_name_end - word_name), %edx
	call	count
	movl	$241, %ebx
	cmpq	$1, %rax
	jne	failed
	leaq	inner_name(%rip), %rsi
	movl	$(inner_name_end - inner_name), %edx
	call	count
	movl	$242, %ebx
	cmpq	$1, %rax
	jne	failed
	movl	$217, %eax		/* getdents64, past the last name */
	movq	%r14, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	syscall
	movl	$243, %ebx
	testq	%rax, %rax
	jnz	failed
	leaq	began(%rip), %rsi
	call	now
	movl	$LOOKS, %r12d
1:	call	look_at_word
	movl	$244, %ebx
	testq	%rax, %rax
	jnz	failed
	decl	%r12d
	jnz	1b
	movl	$LOOKS, %ecx
	leaq	look_cost(%rip), %rsi
	movl	$(look_cost_end - look_cost), %edx
	leaq	look_digits_end(%rip), %rdi
	call	say_cost
	leaq	began(%rip), %rsi
	call	now
	movl	$LOOKS, %r12d
1:	leaq	word_path(%rip), %rdi
	call	read_whole
	movl	$245, %ebx
	js	failed
	decl	%r12d
	jnz	1b
	movl	$LOOKS, %ecx
	leaq	read_cost(%rip), %rsi
	movl	$(read_cost_end - read_cost), %edx
	leaq	read_digits_end(%rip), %rdi
	call	say_cost
	movl	$165, %eax		/* mount, to be written from now on */
	leaq	shared_name(%rip), %rdi
	leaq	shared_dir(%rip), %rsi
	leaq	shared_type(%rip), %rdx
	movl	$MS_REMOUNT, %r10d
	leaq	shared_options(%rip), %r8
	syscall
	movl	$246, %ebx
	testq	%rax, %rax
	jnz	failed
	/* The word twice, the second time at the end, then cut to one and a half. */
	movl	$247, %ebx
	call	write_made
	js	failed
	movq	%rax, %r14
	movl	$1, %eax		/* write */
	movq	%r14, %rdi
	leaq	word(%rip), %rsi
	movl	$(word_end - word), %edx
	syscall
	movl	$248, %ebx
	cmpq	$(word_end - word), %rax
	jne	failed
	movl	$285, %eax		/* fallocate */
	movq	%r14, %rdi
	xorl	%esi, %esi
	xorl	%edx, %edx
	movl	$PAGE, %r10d
	syscall
	movl	$255, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$8, %eax		/* lseek, to its end */
	movq	%r14, %rdi
	xorl	%esi, %esi
	movl	$2, %edx
	syscall
	cmpq	$PAGE, %rax
	jne	failed
	movl	$77, %eax		/* ftruncate */
	movq	%r14, %rdi
	movl	$CUT, %esi
	syscall
	movl	$249, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$74, %eax		/* fsync */
	movq	%r14, %rdi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$3, %eax		/* close */
	movq	%r14, %rdi
	syscall
	movl	$82, %eax		/* rename */
	leaq	made_path(%rip), %rdi
	leaq	moved_path(%rip), %rsi
	syscall
	movl	$250, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$2, %eax		/* open, by the name it had */
	leaq	made_path(%rip), %rdi
	xorl	%esi, %esi
	syscall
	movl	$251, %ebx
	cmpq	$-ENOENT, %rax
	jne	failed
	leaq	moved_path(%rip), %rdi
	call	read_whole
	movl	$252, %ebx
	js	failed
	cmpq	$CUT, %r15
	jne	failed
	leaq	word(%rip), %rsi
	movl	$(word_end - word), %edx
	call	count
	cmpq	$1, %rax
	jne	failed
	movl	$4, %eax		/* stat */
	leaq	moved_path(%rip), %rdi
	leaq	about_file(%rip), %rsi
	syscall
	movl	$93, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$228, %eax		/* clock_gettime */
	movl	$CLOCK_REALTIME, %edi
	leaq	ended(%rip), %rsi
	syscall
	movq	ended(%rip), %rax
	subq	about_file + STAT_CHANGED(%rip), %rax
	addq	$JUST_NOW, %rax		/* either clock may be a little ahead */
	cmpq	$(2 * JUST_NOW), %rax
	ja	failed
	movl	$83, %eax		/* mkdir */
	leaq	box_path(%rip), %rdi
	movl	$0700, %esi
	syscall
	movl	$253, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$84, %eax		/* rmdir */
	leaq	box_path(%rip), %rdi
	syscall
	testq	%rax, %rax
	jnz	failed
	leaq	began(%rip), %rsi
	call	now
	movl	$LOOKS, %r12d
1:	movl	$254, %ebx
	call	write_made
	js	failed
	movq	%rax, %rdi
	movl	$3, %eax		/* close */
	syscall
	movl	$87, %eax		/* unlink */
	leaq	made_path(%rip), %rdi
	syscall
	testq	%rax, %rax
	jnz	failed
	decl	%r12d
	jnz	1b
	movl	$LOOKS, %ecx
	leaq	made_cost(%rip), %rsi
	movl	$(made_cost_end - made_cost), %edx
	leaq	made_digits_end(%rip), %rdi
	call	say_cost

	/* The nineteenth check: r12 is the file, r13 where it is mapped. */
	leaq	mapped_path(%rip), %rdi
	call	open_new
	movl	$226, %ebx
	js	failed
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	word(%rip), %rsi
	movl	$(word_end - word), %edx
	syscall
	cmpq	$(word_end - word), %rax
	jne	failed
	movl	$PAGE, %esi
	movl	$MAP_SHARED, %r10d
	call	map_file
	movl	$227, %ebx
	js	failed
	movq	%rax, %r13
	cmpb	$'f', (%r13)
	jne	failed
	movb	$'F', (%r13)
	movl	$57, %eax		/* fork */
	syscall
	movl	$228, %ebx
	testq	%rax, %rax
	js	failed
	jz	mapper
	movq	%rax, %r14
	call	await
	movl	$228, %ebx
	cmpl	$(7 << 8), %eax
	jne	failed
	cmpb	$'R', 1(%r13)
	jne	failed
	movl	$17, %eax		/* pread64 */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$2, %edx
	xorl	%r10d, %r10d
	syscall
	movl	$229, %ebx
	cmpw	$('F' | 'R' << 8), text(%rip)
	jne	failed
	movl	$18, %eax		/* pwrite64 */
	movq	%r12, %rdi
	leaq	mapped_path(%rip), %rsi
	movl	$1, %edx
	movl	$2, %r10d
	syscall
	movl	$230, %ebx
	cmpb	$'/', 2(%r13)
	jne	failed
	movl	$PAGE, %esi		/* one of its own */
	movl	$MAP_PRIVATE, %r10d
	call	map_file
	movl	$205, %ebx
	js	failed
	movb	$'x', (%rax)
	cmpb	$'R', 1(%rax)
	jne	failed
	cmpb	$'F', (%r13)
	jne	failed
	movl	$74, %eax		/* fsync */
	movq	%r12, %rdi
	syscall
	movl	$206, %ebx
	testq	%rax, %rax
	jnz	failed
	cmpb	$'F', (%r13)
	jne	failed
	/* The folder in a second place: r15 is the file there, r14 where that is mapped. */
	movl	$83, %eax		/* mkdir */
	leaq	twice_dir(%rip), %rdi
	movl	$0700, %esi
	syscall
	movl	$165, %eax		/* mount */
	leaq	shared_name(%rip), %rdi
	leaq	twice_dir(%rip), %rsi
	leaq	shared_type(%rip), %rdx
	movl	$MS_RDONLY, %r10d
	leaq	shared_options(%rip), %r8
	syscall
	movl	$225, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$2, %eax		/* open */
	leaq	twice_path(%rip), %rdi
	movl	$O_RDWR, %esi
	syscall
	cmpq	$-EROFS, %rax
	jne	failed
	movl	$2, %eax		/* open */
	leaq	twice_path(%rip), %rdi
	xorl	%esi, %esi
	syscall
	testq	%rax, %rax
	js	failed
	movq	%rax, %r15
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$PAGE, %esi
	movl	$1, %edx
	movl	$MAP_SHARED, %r10d
	movq	%r15, %r8
	xorl	%r9d, %r9d
	syscall
	testq	%rax, %rax
	js	failed
	movq	%rax, %r14
	cmpb	$'F', (%r14)
	jne	failed
	movl	$77, %eax		/* ftruncate */
	movq	%r12, %rdi
	xorl	%esi, %esi
	syscall
	movl	$207, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$18, %eax		/* pwrite64 */
	movq	%r12, %rdi
	leaq	word(%rip), %rsi
	movl	$(word_end - word), %edx
	xorl	%r10d, %r10d
	syscall
	cmpq	$(word_end - word), %rax
	jne	failed
	cmpb	$'f', (%r13)
	jne	failed
	movb	$'F', (%r13)
	movl	$210, %ebx
	cmpb	$'F', (%r14)
	jne	failed
	movl	$11, %eax		/* munmap */
	movq	%r14, %rdi
	movl	$PAGE, %esi
	syscall
	movl	$3, %eax		/* close */
	movq	%r15, %rdi
	syscall
	movl	$166, %eax		/* umount2 */
	leaq	twice_dir(%rip), %rdi
	xorl	%esi, %esi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$11, %eax		/* munmap */
	movq	%r13, %rdi
	movl	$PAGE, %esi
	syscall
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall

	leaq	long_path(%rip), %rdi
	call	open_new
	movl	$208, %ebx
	js	failed
	movl	$77, %eax		/* ftruncate */
	movq	%r12, %rdi
	movl	$LONG, %esi
	syscall
	testq	%rax, %rax
	jnz	failed
	leaq	began(%rip), %rsi
	call	now
	movl	$LONG_ROUNDS, %r15d
1:	movl	$LONG, %esi
	movl	$MAP_SHARED, %r10d
	call	map_file
	movl	$208, %ebx
	js	failed
	movl	$(LONG / PIECE), %ecx
	movq	%rax, %rdi
2:	incb	(%rdi)
	addq	$PIECE, %rdi
	decl	%ecx
	jnz	2b
	movq	%rax, %rdi
	movl	$11, %eax		/* munmap */
	movl	$LONG, %esi
	syscall
	testq	%rax, %rax
	jnz	failed
	decl	%r15d
	jnz	1b
	movl	$17, %eax		/* pread64, of the last byte that was written */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$1, %edx
	movl	$(LONG - PIECE), %r10d
	syscall
	movl	$209, %ebx
	cmpb	$LONG_ROUNDS, text(%rip)
	jne	failed
	movl	$77, %eax		/* ftruncate */
	movq	%r12, %rdi
	xorl	%esi, %esi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$87, %eax		/* unlink */
	leaq	long_path(%rip), %rdi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$(LONG / PIECE * LONG_ROUNDS), %ecx
	leaq	piece_cost(%rip), %rsi
	movl	$(piece_cost_end - piece_cost), %edx
	leaq	piece_digits_end(%rip), %rdi
	call	say_cost

	/* The twentieth check. */
	leaq	jumper(%rip), %rbx
	call	forked
	movl	$10, %ebx
	cmpl	$SIGSEGV, %eax
	jne	failed

	/* The twenty-first check: r12 is the file, r13 and r15 where it is mapped. */
	movl	$2, %eax		/* open */
	leaq	lost_path(%rip), %rdi
	movl	$O_RDWR, %esi
	xorl	%edx, %edx
	syscall
	cmpq	$-ENOENT, %rax
	je	3f
	movl	$11, %ebx
	movq	%rax, %r12
	testq	%rax, %rax
	js	failed
	movl	$LOST, %esi
	movl	$MAP_PRIVATE, %r10d
	call	map_file
	movl	$12, %ebx
	js	failed
	movq	%rax, %r15
	movl	$LOST, %esi
	movl	$MAP_SHARED, %r10d
	call	map_file
	js	failed
	movq	%rax, %r13
	movl	$13, %ebx
	cmpb	$'d', (%r13)
	jne	failed
	leaq	lose_path(%rip), %rdi
	movq	%r12, %r14
	call	open_new
	movq	%r14, %r12
	movl	$14, %ebx
	js	failed
	movl	$LOOKS_LOST, %r14d
1:	movl	$21, %eax		/* access */
	leaq	gone_path(%rip), %rdi
	xorl	%esi, %esi
	syscall
	testq	%rax, %rax
	jz	2f
	movl	$35, %eax		/* nanosleep */
	leaq	short_sleep(%rip), %rdi
	xorl	%esi, %esi
	syscall
	decl	%r14d
	jnz	1b
	movl	$15, %ebx
	jmp	failed
2:	leaq	lost_reader(%rip), %rbx
	call	forked
	movl	$16, %ebx
	cmpl	$SIGBUS, %eax
	jne	failed
	leaq	lost_writer(%rip), %rbx
	call	forked
	movl	$17, %ebx
	cmpl	$SIGBUS, %eax
	jne	failed
	/* The kernel copies from the page as its own. */
	movl	$39, %eax		/* getpid */
	syscall
	movl	%eax, %edi
	leaq	text(%rip), %rax
	movq	%rax, lost_to(%rip)
	leaq	(3 * PIECE)(%r13), %rax
	movq	%rax, lost_from(%rip)
	movl	$310, %eax		/* process_vm_readv */
	leaq	lost_to(%rip), %rsi
	movl	$1, %edx
	leaq	lost_from(%rip), %r10
	movl	$1, %r8d
	xorl	%r9d, %r9d
	syscall
	movl	$18, %ebx
	cmpq	$-EFAULT, %rax
	jne	failed
	/* And changes a word of it. */
	movl	$202, %eax		/* futex */
	leaq	nobody(%rip), %rdi
	movl	$FUTEX_WAKE_OP, %esi
	movl	$1, %edx
	movl	$1, %r10d
	leaq	(4 * PIECE)(%r13), %r8
	xorl	%r9d, %r9d		/* put 0 in it */
	syscall
	movl	$19, %ebx
	cmpq	$-EIO, %rax
	jne	failed
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	lost_line(%rip), %rsi
	movl	$(lost_line_end - lost_line), %edx
	syscall
3:
	/* The twenty-second check: r12 is at the next place to map. */
	leaq	far_places(%rip), %r12
4:	movq	(%r12), %rdi
	testq	%rdi, %rdi
	jz	5f
	movl	$9, %eax		/* mmap */
	movl	$4096, %esi
	movl	$7, %edx		/* to read, write and run */
	movl	$0x100022, %r10d	/* PRIVATE, ANONYMOUS, FIXED_NOREPLACE */
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$219, %ebx
	cmpq	(%r12), %rax
	jne	failed
	movabsq	$0xc30000002ab8, %rcx	/* movl $42, %eax; ret */
	movq	%rcx, (%rax)
	call	*%rax
	movl	$220, %ebx
	cmpl	$42, %eax
	jne	failed
	addq	$8, %r12
	jmp	4b
5:
	/*
	 * 23. Each run's places are held against the first run's: r13 and r15 gather the bits in
	 * which a mapping and a stack were ever elsewhere. A bit that is never among them in
	 * seven runs is one that is not chosen at random, but for one time in 128, so what is
	 * asked for is one of several bits.
	 */
	movl	$2, %eax		/* open, to write */
	leaq	random_path(%rip), %rdi
	movl	$1, %esi
	xorl	%edx, %edx
	syscall
	movl	$185, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %rdi
	movl	$1, %eax		/* write */
	leaq	most_random(%rip), %rsi
	movl	$2, %edx
	syscall
	movl	$186, %ebx
	cmpq	$2, %rax
	jne	failed
	movl	$22, %eax		/* pipe */
	leaq	places_pipe(%rip), %rdi
	syscall
	movl	$187, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$33, %eax		/* dup2 */
	movl	places_pipe + 4(%rip), %edi
	movl	$PLACES_FILE, %esi
	syscall
	cmpq	$PLACES_FILE, %rax
	jne	failed
	leaq	own_path(%rip), %rax
	movq	%rax, own_arguments(%rip)
	leaq	tell_places(%rip), %rax
	movq	%rax, own_arguments + 8(%rip)
	xorl	%r13d, %r13d
	xorl	%r15d, %r15d
	movl	$PLACES_RUNS, %r12d
1:	leaq	teller(%rip), %rbx
	call	forked
	movl	$188, %ebx
	cmpl	$0x700, %eax
	jne	failed
	xorl	%eax, %eax		/* read */
	movl	places_pipe(%rip), %edi
	leaq	places(%rip), %rsi
	movl	$16, %edx
	syscall
	movl	$189, %ebx
	cmpq	$16, %rax
	jne	failed
	movq	places(%rip), %rax
	movq	places + 8(%rip), %rcx
	cmpl	$PLACES_RUNS, %r12d
	jne	2f
	movq	%rax, first_places(%rip)
	movq	%rcx, first_places + 8(%rip)
2:	xorq	first_places(%rip), %rax
	orq	%rax, %r13
	xorq	first_places + 8(%rip), %rcx
	orq	%rcx, %r15
	decl	%r12d
	jnz	1b
	movl	$190, %ebx
	shrq	$40, %r13		/* only with more than 28 bits */
	jz	failed
	movl	$199, %ebx
	shrq	$26, %r15
	jz	failed

	/* 24. */
	leaq	filtered(%rip), %rbx
	call	forked
	movl	%eax, %ebx
	shrl	$8, %ebx		/* a child that failed says where */
	cmpl	$SIGSYS, %eax
	jne	failed

	/* 25. r12 is the timer's file, r13 the epoll. */
	movl	$283, %eax		/* timerfd_create */
	movl	$1, %edi		/* CLOCK_MONOTONIC */
	xorl	%esi, %esi
	syscall
	movl	$30, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r12
	movl	$286, %eax		/* timerfd_settime */
	movq	%r12, %rdi
	xorl	%esi, %esi
	leaq	once_soon(%rip), %rdx
	xorl	%r10d, %r10d
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$291, %eax		/* epoll_create1 */
	xorl	%edi, %edi
	syscall
	movl	$36, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r13
	movl	$233, %eax		/* epoll_ctl: to be read */
	movq	%r13, %rdi
	movl	$1, %esi
	movq	%r12, %rdx
	leaq	when_read(%rip), %r10
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$232, %eax		/* epoll_wait */
	movq	%r13, %rdi
	leaq	text(%rip), %rsi
	movl	$1, %edx
	movl	$10000, %r10d
	syscall
	movl	$37, %ebx
	cmpq	$1, %rax
	jne	failed
	cmpl	$0x64, text + 4(%rip)
	jne	failed
	movl	$3, %eax		/* close */
	movq	%r13, %rdi
	syscall
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$319, %eax		/* memfd_create */
	leaq	shared_name(%rip), %rdi
	xorl	%esi, %esi
	syscall
	movl	$38, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r12
	movl	$77, %eax		/* ftruncate */
	movq	%r12, %rdi
	movl	$PAGE, %esi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$PAGE, %esi
	movl	$MAP_SHARED, %r10d
	call	map_file
	js	failed
	movq	%rax, %r13
	movb	$'a', (%r13)
	leaq	sharer(%rip), %rbx
	call	forked
	movl	$39, %ebx
	cmpl	$0x700, %eax
	jne	failed
	cmpb	$'b', (%r13)
	jne	failed
	movl	$28, %eax		/* madvise: not needed. The file has it still. */
	movq	%r13, %rdi
	movl	$PAGE, %esi
	movl	$4, %edx
	syscall
	movl	$40, %ebx
	testq	%rax, %rax
	jnz	failed
	cmpb	$'b', (%r13)
	jne	failed
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$9, %eax		/* mmap, memory of its own */
	xorl	%edi, %edi
	movl	$PAGE, %esi
	movl	$READ_WRITE, %edx
	movl	$MAP_OWN, %r10d
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$43, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r13
	movb	$'c', (%r13)
	movl	$28, %eax		/* madvise: not needed. Nobody has it any more. */
	movq	%r13, %rdi
	movl	$PAGE, %esi
	movl	$4, %edx
	syscall
	testq	%rax, %rax
	jnz	failed
	cmpb	$0, (%r13)
	jne	failed

	/* 26. */
	movl	$133, %eax		/* mknod */
	leaq	disk_path(%rip), %rdi
	movl	$A_DISK, %esi
	movl	$FIRST_DISK, %edx
	syscall
	movl	$45, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$83, %eax		/* mkdir */
	leaq	image_dir(%rip), %rdi
	movl	$0755, %esi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$165, %eax		/* mount */
	leaq	disk_path(%rip), %rdi
	leaq	image_dir(%rip), %rsi
	leaq	image_type(%rip), %rdx
	movl	$MS_RDONLY, %r10d
	leaq	image_options(%rip), %r8
	syscall
	cmpq	$-ENXIO, %rax
	je	5f
	movl	$46, %ebx
	testq	%rax, %rax
	jnz	failed
	/* The option goes when the disk cannot do it. */
	leaq	mounts_path(%rip), %rdi
	call	read_whole
	movl	$47, %ebx
	js	failed
	leaq	image_options(%rip), %rsi
	movl	$(image_options_end - image_options), %edx
	call	count
	cmpq	$1, %rax
	jne	failed
	movl	$2, %eax		/* open, to read */
	leaq	numbers_path(%rip), %rdi
	xorl	%esi, %esi
	syscall
	movl	$48, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r12
	movl	$NUMBERS, %esi
	movl	$MAP_PRIVATE, %r10d
	call	map_file
	js	failed
	movq	%rax, %r13
	leaq	began(%rip), %rsi
	call	now
	/* A line of the file is its own number in seven digits: 512 lines are in a page. */
	movl	$49, %ebx
	xorl	%r8d, %r8d
1:	movq	%r8, %rsi
	shlq	$12, %rsi
	addq	%r13, %rsi
	xorl	%eax, %eax
	movl	$7, %ecx
2:	movzbl	(%rsi), %edx
	imull	$10, %eax, %eax
	leal	-'0'(%rax,%rdx), %eax
	incq	%rsi
	decl	%ecx
	jnz	2b
	movl	%r8d, %edx
	shll	$9, %edx
	cmpl	%edx, %eax
	jne	failed
	incl	%r8d
	cmpl	$(NUMBERS / PAGE), %r8d
	jne	1b
	pushq	%r12
	pushq	%r13
	movl	$(NUMBERS / PAGE), %ecx
	leaq	disk_cost(%rip), %rsi
	movl	$(disk_cost_end - disk_cost), %edx
	leaq	disk_digits_end(%rip), %rdi
	call	say_cost
	popq	%r13
	popq	%r12
	movb	$'x', IN_NUMBERS(%r13)
	movl	$17, %eax		/* pread64 */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	movl	$IN_NUMBERS, %r10d
	syscall
	movl	$50, %ebx
	cmpq	$8, %rax
	jne	failed
	movq	number_there(%rip), %rax
	cmpq	%rax, text(%rip)
	jne	failed
	movb	$'x', %al
	cmpq	%rax, IN_NUMBERS(%r13)
	jne	failed
	leaq	again(%rip), %rax
	movq	%rax, own_arguments + 8(%rip)
	leaq	began(%rip), %rsi
	call	now
	movl	$PROCESSES, %r12d
3:	leaq	from_disk(%rip), %rbx
	call	forked
	movl	$55, %ebx
	cmpl	$0x700, %eax
	jne	failed
	decl	%r12d
	jnz	3b
	movl	$PROCESSES, %ecx
	leaq	ran_cost(%rip), %rsi
	movl	$(ran_cost_end - ran_cost), %edx
	leaq	ran_digits_end(%rip), %rdi
	call	say_cost
5:
	/* 27. */
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	movl	$57, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %rdi
	movl	$16, %eax		/* ioctl */
	movl	$SIOCSIFFLAGS, %esi
	leaq	loopback(%rip), %rdx
	syscall
	movl	$58, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$3, %eax		/* close */
	syscall
	movl	$AF_INET, %r14d
	leaq	at_four(%rip), %r15
	call	connected
	movl	$AF_INET6, %r14d
	leaq	at_six(%rip), %r15
	call	connected

	/* 28. */
	leaq	first_path(%rip), %rdi
	call	read_whole
	js	1f
	movl	$69, %ebx
	cmpq	$(word_end - word), %r15
	jne	failed
	leaq	word(%rip), %rsi
	movl	$(word_end - word), %edx
	call	count
	cmpq	$1, %rax
	jne	failed
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	first_line(%rip), %rsi
	movl	$(first_line_end - first_line), %edx
	syscall
1:

	/* 29. A page that began as zeros: it is in this process's own memory. */
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$PAGE, %esi
	movl	$3, %edx		/* to read and to write */
	movl	$MAP_OWN, %r10d
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$75, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r13
	movl	$1, (%r13)
	movl	$22, %eax		/* pipe */
	leaq	family(%rip), %rdi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$57, %eax		/* fork */
	syscall
	testq	%rax, %rax
	jz	not_yet
	movl	$75, %ebx
	js	failed
	movq	%rax, %r14
	movl	$2, (%r13)
	movl	$1, %eax		/* write: now the child may look */
	movl	family + 4(%rip), %edi
	leaq	first_line(%rip), %rsi
	movl	$1, %edx
	syscall
	call	await
	movl	$76, %ebx
	cmpl	$(7 << 8), %eax
	jne	failed
	cmpl	$2, (%r13)
	jne	failed

	/* 30. */
	movl	$133, %eax		/* mknod */
	leaq	spare_path(%rip), %rdi
	movl	$A_DISK, %esi
	movl	$SECOND_DISK, %edx
	syscall
	movl	$78, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$2, %eax		/* open */
	leaq	spare_path(%rip), %rdi
	movl	$O_RDWR, %esi
	syscall
	cmpq	$-ENXIO, %rax
	je	1f
	testq	%rax, %rax
	js	failed
	movq	%rax, %r12
	movl	$18, %eax		/* pwrite64 */
	movq	%r12, %rdi
	leaq	spare_word(%rip), %rsi
	movl	$(spare_word_end - spare_word), %edx
	movl	$(PAGE + 100), %r10d
	syscall
	movl	$79, %ebx
	cmpq	$(spare_word_end - spare_word), %rax
	jne	failed
	movl	$18, %eax		/* pwrite64 */
	movl	$(2 * PAGE + 100), %r10d
	syscall
	cmpq	$(spare_word_end - spare_word), %rax
	jne	failed
	movl	$74, %eax		/* fsync */
	movq	%r12, %rdi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$16, %eax		/* ioctl */
	movl	$BLKDISCARD, %esi
	leaq	spare_range(%rip), %rdx
	syscall
	movl	$90, %ebx
	testq	%rax, %rax
	jnz	failed
	leaq	spare_file(%rip), %rdi
	call	read_whole
	movl	$80, %ebx
	js	failed
	leaq	spare_word(%rip), %rsi
	movl	$(spare_word_end - spare_word), %edx
	call	count
	cmpq	$1, %rax
	jne	failed
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$LARGE_LAST, %esi
	movl	$READ_WRITE, %edx
	movl	$MAP_OWN, %r10d
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$79, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r14
	movl	$LARGE_FIRST, %r15d
5:	xorl	%ecx, %ecx
6:	leaq	(%r15,%rcx), %rax
	movq	%rax, (%r14,%rcx)
	addq	$8, %rcx
	cmpq	%r15, %rcx
	jb	6b
	movl	$18, %eax		/* pwrite64 */
	movq	%r12, %rdi
	movq	%r14, %rsi
	movq	%r15, %rdx
	movq	%r15, %r10
	syscall
	cmpq	%r15, %rax
	jne	failed
	addq	%r15, %r15
	cmpq	$LARGE_LAST, %r15
	jbe	5b
	movl	$74, %eax		/* fsync */
	movq	%r12, %rdi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$2, %eax		/* open, to read */
	leaq	spare_file(%rip), %rdi
	xorl	%esi, %esi
	syscall
	movl	$80, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %rbp
	movl	$LARGE_FIRST, %r15d
7:	movl	$17, %eax		/* pread64 */
	movq	%rbp, %rdi
	movq	%r14, %rsi
	movq	%r15, %rdx
	movq	%r15, %r10
	syscall
	cmpq	%r15, %rax
	jne	failed
	xorl	%ecx, %ecx
8:	leaq	(%r15,%rcx), %rax
	cmpq	%rax, (%r14,%rcx)
	jne	failed
	addq	$8, %rcx
	cmpq	%r15, %rcx
	jb	8b
	addq	%r15, %r15
	cmpq	$LARGE_LAST, %r15
	jbe	7b
	movl	$3, %eax		/* close */
	movq	%rbp, %rdi
	syscall
	movl	$11, %eax		/* munmap */
	movq	%r14, %rdi
	movl	$LARGE_LAST, %esi
	syscall
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	large_line(%rip), %rsi
	movl	$(large_line_end - large_line), %edx
	syscall
1:

	/* 31. */
	leaq	packet_program(%rip), %rax
	movq	%rax, packet_load + 8(%rip)
	leaq	packet_license(%rip), %rax
	movq	%rax, packet_load + 16(%rip)
	movl	$321, %eax		/* bpf */
	movl	$5, %edi		/* BPF_PROG_LOAD */
	leaq	packet_load(%rip), %rsi
	movl	$(packet_load_end - packet_load), %edx
	syscall
	movl	$88, %ebx
	testq	%rax, %rax
	js	failed
	movl	%eax, packet_ask(%rip)
	leaq	packet_told(%rip), %rax
	movq	%rax, packet_ask + 8(%rip)
	movl	$321, %eax		/* bpf */
	movl	$15, %edi		/* BPF_OBJ_GET_INFO_BY_FD */
	leaq	packet_ask(%rip), %rsi
	movl	$16, %edx
	syscall
	movl	$89, %ebx
	testq	%rax, %rax
	jnz	failed
	cmpl	$0, packet_told + 16(%rip)	/* jited_prog_len */
	je	failed

	/* 32. */
	movl	$321, %eax		/* bpf */
	xorl	%edi, %edi		/* BPF_MAP_CREATE */
	leaq	large_map(%rip), %rsi
	movl	$(large_map_end - large_map), %edx
	syscall
	movl	$94, %ebx
	testq	%rax, %rax
	js	failed
	movl	%eax, large_put(%rip)
	leaq	large_key(%rip), %rax
	movq	%rax, large_put + 8(%rip)
	leaq	stacks(%rip), %rax	/* any bytes there are do */
	movq	%rax, large_put + 16(%rip)
1:	movl	$321, %eax		/* bpf */
	movl	$2, %edi		/* BPF_MAP_UPDATE_ELEM */
	leaq	large_put(%rip), %rsi
	movl	$32, %edx
	syscall
	testq	%rax, %rax
	jnz	failed
	incl	large_key(%rip)
	cmpl	$LARGE_ELEMENTS, large_key(%rip)
	jb	1b

	/* 33. The kernel's programs for events and for probes are taken. */
	movl	$BPF_EVENT, %edi
	call	small_program
	movl	$162, %ebx
	testq	%rax, %rax
	js	failed
	movl	$BPF_PROBE, %edi
	call	small_program
	testq	%rax, %rax
	js	failed
	movl	%eax, says_no(%rip)

	/* The number of the kind of event that a probe is. */
	movl	$83, %eax		/* mkdir */
	leaq	sysfs_dir(%rip), %rdi
	movl	$0700, %esi
	syscall
	movl	$165, %eax		/* mount */
	leaq	sysfs_name(%rip), %rdi
	leaq	sysfs_dir(%rip), %rsi
	leaq	sysfs_name(%rip), %rdx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	syscall
	leaq	probe_kind_path(%rip), %rdi
	call	read_whole
	movl	$163, %ebx
	js	failed
	leaq	text(%rip), %rsi
	xorl	%eax, %eax
1:	movzbl	(%rsi), %ecx
	subl	$'0', %ecx
	cmpl	$9, %ecx
	ja	2f
	imull	$10, %eax
	addl	%ecx, %eax
	incq	%rsi
	jmp	1b
2:	testl	%eax, %eax
	jz	failed
	movl	%eax, probe_event(%rip)

	leaq	own_path(%rip), %rax
	movq	%rax, probe_event + 56(%rip)
	movl	$164, %ebx
	xorl	%r12d, %r12d
	leaq	probed_places(%rip), %r13
	leaq	probe_files(%rip), %r14
1:	movq	(%r13,%r12,8), %rdi
	call	probe_at
	testq	%rax, %rax
	js	failed
	movl	%eax, (%r14,%r12,4)
	incl	%r12d
	cmpl	$PROBES, %r12d
	jb	1b
	movq	$1, probe_event + 8(%rip)	/* the return of the function there */
	leaq	probed(%rip), %rdi
	call	probe_at
	testq	%rax, %rax
	js	failed
	movl	%eax, return_file(%rip)
	movq	$0, probe_event + 8(%rip)
	leaq	probed(%rip), %rdi
	call	probe_at
	testq	%rax, %rax
	js	failed
	movl	%eax, refused_file(%rip)
	movl	$16, %eax		/* ioctl */
	movl	refused_file(%rip), %edi
	movl	$SET_BPF, %esi
	movl	says_no(%rip), %edx
	syscall
	movl	$165, %ebx
	testq	%rax, %rax
	jnz	failed

	/* The function finds what it works with, and keeps the registers it does not write. */
	leaq	probe_text(%rip), %rbp
	leaq	probe_copy(%rip), %rdi
	xorl	%r12d, %r12d
	call	probed
	movl	$166, %ebx
	cmpl	$3, %r12d
	jne	failed
	leaq	probe_word(%rip), %rax
	cmpq	%rax, %rdx
	jne	failed
	cmpl	$(PROBE_VALUE + 1), probe_word(%rip)
	jne	failed
	movq	%xmm1, %rax
	cmpl	$(PROBE_VALUE + 1), %eax
	jne	failed
	leaq	probe_text + 5(%rip), %rax
	cmpq	%rax, %rsi
	jne	failed
	leaq	probe_copy + 5(%rip), %rax
	cmpq	%rax, %rdi
	jne	failed
	cmpb	$'e', probe_copy + 4(%rip)
	jne	failed

	/* A fault of a probed instruction is the instruction's, at its own place. */
	leaq	fault_handler(%rip), %rax
	movq	%rax, action(%rip)
	movq	$(SA_SIGINFO | SA_RESTORER | SA_ONSTACK), action + 8(%rip)
	leaq	restorer(%rip), %rax
	movq	%rax, action + 16(%rip)
	movl	$SIGSEGV, %edi
	call	act
	leaq	probed_fault_after(%rip), %rax
	movq	%rax, fault_goes_on(%rip)
	movl	$0, seen(%rip)
	movabsq	$VALUE, %rax
	movq	%rax, %xmm0
	movq	%rax, %r12
	movl	$NOWHERE, %ecx
probed_fault:
	movq	%rax, (%rcx)
probed_fault_after:
	movl	$167, %ebx
	cmpl	$SIGSEGV, seen(%rip)
	jne	failed
	call	whole
	jne	failed
	leaq	probed_fault(%rip), %rax
	cmpq	%rax, fault_was_at(%rip)
	jne	failed

	movl	$168, %ebx
	xorl	%r12d, %r12d
1:	movl	(%r14,%r12,4), %edi
	call	counted
	cmpq	$1, %rax
	jne	failed
	incl	%r12d
	cmpl	$PROBES, %r12d
	jb	1b
	movl	return_file(%rip), %edi
	call	counted
	cmpq	$1, %rax
	jne	failed
	movl	refused_file(%rip), %edi
	call	counted
	testq	%rax, %rax
	jnz	failed
	/* Without its probes the function is what it was. */
	xorl	%r12d, %r12d
1:	movl	$3, %eax		/* close */
	movl	(%r14,%r12,4), %edi
	syscall
	incl	%r12d
	cmpl	$(PROBES + 2), %r12d	/* the other two files follow */
	jb	1b
	movl	$169, %ebx
	leaq	probe_text(%rip), %rbp
	leaq	probe_copy(%rip), %rdi
	movl	$PROBE_VALUE, probe_word(%rip)
	xorl	%r12d, %r12d
	call	probed
	cmpl	$3, %r12d
	jne	failed
	cmpb	$0xcc, probed(%rip)
	je	failed

	/* The program on the disk, whose pages are the host's, where there is one. */
	leaq	image_program(%rip), %rax
	movq	%rax, probe_event + 56(%rip)
	movq	$2, probe_event + 40(%rip)	/* those this one makes are counted too */
	leaq	_start(%rip), %rdi
	call	probe_at
	cmpq	$-ENOENT, %rax
	je	2f
	movl	$170, %ebx
	testq	%rax, %rax
	js	failed
	movl	%eax, return_file(%rip)
	movl	$2, %r12d
1:	leaq	from_disk(%rip), %rbx
	call	forked
	movl	$174, %ebx
	cmpl	$0x700, %eax
	jne	failed
	decl	%r12d
	jnz	1b
	movl	return_file(%rip), %edi
	call	counted
	movl	$175, %ebx
	cmpq	$2, %rax
	jne	failed
2:
	/* 34. */
	call	faults
	movq	usage(%rip), %rax
	orq	usage + 8(%rip), %rax
	movl	$176, %ebx
	jz	failed

	/*
	 * 35. The number of the device for the host's program is in /proc/misc, one to a line
	 * before its name. The program sends back what it is sent.
	 */
	leaq	misc_path(%rip), %rdi
	call	read_whole
	movl	$177, %ebx
	js	failed
	leaq	text(%rip), %rdi
	addq	%rdi, %r15		/* where what was read ends */
1:	xorl	%edx, %edx
2:	cmpq	%r15, %rdi
	jae	9f			/* the host gave no such program */
	movzbl	(%rdi), %eax
	incq	%rdi
	cmpb	$'\n', %al
	je	1b
	subl	$'0', %eax
	cmpl	$9, %eax
	ja	3f
	imull	$10, %edx, %edx
	addl	%eax, %edx
	jmp	2b
3:	cmpl	$0x74736f68, (%rdi)	/* "host" */
	jne	2b
	cmpl	$0x6863652d, 4(%rdi)	/* "-ech" */
	jne	2b
	cmpb	$'o', 8(%rdi)
	jne	2b
	movl	%edx, %eax		/* the minor number, in two parts */
	andl	$0xff, %eax
	andl	$~0xff, %edx
	shll	$12, %edx
	leal	(10 << 8)(%rax,%rdx), %edx
	movl	$133, %eax		/* mknod */
	leaq	link_path(%rip), %rdi
	movl	$(0020000 | 0600), %esi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$2, %eax		/* open */
	leaq	link_path(%rip), %rdi
	movl	$O_RDWR, %esi
	syscall
	testq	%rax, %rax
	js	failed
	movq	%rax, %rdi
	movl	$178, %ebx
	movl	$16, %eax		/* ioctl */
	movl	$HOSTED_LINK_CONNECT, %esi
	syscall
	testq	%rax, %rax
	js	failed
	movq	%rax, %r12

	/* Nothing came yet, and there is room to send. */
	movl	$182, %ebx
	movl	%r12d, link_wait(%rip)
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	xorl	%edx, %edx
	syscall
	cmpq	$1, %rax
	jne	failed
	cmpw	$4, link_wait + 6(%rip)	/* POLLOUT */
	jne	failed

	/* As much as waits on its way at most, and half of that back. */
	leaq	text(%rip), %rdi
	xorl	%eax, %eax
1:	movl	%eax, (%rdi,%rax,4)
	incl	%eax
	cmpl	$(TEXT_SIZE / 8), %eax
	jb	1b
	movl	$179, %ebx
	movl	$44, %eax		/* sendto */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$(TEXT_SIZE / 2), %edx
	movl	$0x4000, %r10d		/* MSG_NOSIGNAL */
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
	syscall
	cmpq	$(TEXT_SIZE / 2), %rax
	jne	failed
	movl	$180, %ebx
	movl	$45, %eax		/* recvfrom */
	leaq	text + TEXT_SIZE / 2(%rip), %rsi
	movl	$0x100, %r10d		/* MSG_WAITALL */
	syscall
	cmpq	$(TEXT_SIZE / 2), %rax
	jne	failed
	movl	$181, %ebx
	leaq	text(%rip), %rdi
	xorl	%eax, %eax
1:	cmpl	%eax, TEXT_SIZE / 2(%rdi,%rax,4)
	jne	failed
	incl	%eax
	cmpl	$(TEXT_SIZE / 8), %eax
	jb	1b

	/* A word there and back, again and again. */
	leaq	began(%rip), %rsi
	call	now
	movl	$1000, %r13d
1:	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	syscall
	movl	$179, %ebx
	cmpq	$8, %rax
	jne	failed
	xorl	%eax, %eax		/* read */
	syscall
	movl	$180, %ebx
	cmpq	$8, %rax
	jne	failed
	decl	%r13d
	jnz	1b
	movq	%r12, %rbx
	leaq	link_cost(%rip), %rsi
	movl	$(link_cost_end - link_cost), %edx
	leaq	link_digits_end(%rip), %rdi
	movl	$1000, %ecx
	call	say_cost

	/* This side is done: nothing is read any more, and nothing can be sent. */
	movl	$48, %eax		/* shutdown */
	movq	%rbx, %rdi
	movl	$2, %esi
	syscall
	movl	$183, %ebx
	testq	%rax, %rax
	jnz	failed
	xorl	%eax, %eax		/* read */
	leaq	text(%rip), %rsi
	movl	$8, %edx
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$44, %eax		/* sendto */
	movl	$0x4000, %r10d
	syscall
	cmpq	$-EPIPE, %rax
	jne	failed
	movl	$3, %eax		/* close */
	syscall
	testq	%rax, %rax
	jnz	failed

9:
	/* 36. In a child, so that what it has mapped goes with it. */
	leaq	bringer(%rip), %rbx
	call	forked
	movl	%eax, %ebx
	shrl	$8, %ebx		/* the status it ended with names the check */
	cmpl	$0x700, %eax
	je	1f
	testl	%ebx, %ebx
	jnz	failed
	movl	$95, %ebx
	jmp	failed
1:
	/* 37. In a child as well: it is that one's host process that reaches the network. */
	leaq	outsider(%rip), %rbx
	call	forked
	movl	$70, %ebx
	cmpl	$0x700, %eax
	jne	failed
	/* 38. Memory that is mapped, written, freed and unmapped, round after round. */
	xorl	%r12d, %r12d
2:
	movl	$0x21, %r13d		/* SHARED, ANONYMOUS */
	testl	$1, %r12d
	jz	3f
	movl	$0x22, %r13d		/* PRIVATE, ANONYMOUS */
3:
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$CYCLE_SIZE, %esi
	movl	$READ_WRITE, %edx
	movl	%r13d, %r10d
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$3, %ebx
	cmpq	$-4095, %rax
	jae	failed
	movq	%rax, %r14
	/* Each page is zeros at first, and then holds the round and its own number. */
	xorl	%r15d, %r15d
4:
	movq	%r15, %rax
	shlq	$12, %rax
	addq	%r14, %rax
	movl	$4, %ebx
	cmpq	$0, (%rax)
	jne	failed
	cmpq	$0, (PAGE - 8)(%rax)
	jne	failed
	movq	%r12, %rdx
	shlq	$32, %rdx
	orq	%r15, %rdx
	movq	%rdx, (%rax)
	movq	%rdx, (PAGE - 8)(%rax)
	incl	%r15d
	cmpl	$CYCLE_PAGES, %r15d
	jb	4b
	/* The kernel frees the first half: shared memory is removed, its own let go. */
	movl	$28, %eax		/* madvise */
	movq	%r14, %rdi
	movl	$(CYCLE_SIZE / 2), %esi
	movl	$4, %edx		/* DONTNEED */
	cmpl	$0x21, %r13d
	jne	3f
	movl	$9, %edx		/* REMOVE */
3:
	syscall
	movl	$5, %ebx
	testq	%rax, %rax
	jnz	failed
	/* That half is zeros again, and the other half holds what was written. */
	xorl	%r15d, %r15d
5:
	movq	%r15, %rax
	shlq	$12, %rax
	addq	%r14, %rax
	movq	%r12, %rdx
	shlq	$32, %rdx
	orq	%r15, %rdx
	cmpl	$(CYCLE_PAGES / 2), %r15d
	jae	6f
	xorl	%edx, %edx
6:
	movl	$6, %ebx
	cmpq	%rdx, (%rax)
	jne	failed
	cmpq	%rdx, (PAGE - 8)(%rax)
	jne	failed
	incl	%r15d
	cmpl	$CYCLE_PAGES, %r15d
	jb	5b
	movl	$11, %eax		/* munmap */
	movq	%r14, %rdi
	movl	$CYCLE_SIZE, %esi
	syscall
	movl	$8, %ebx
	testq	%rax, %rax
	jnz	failed
	incl	%r12d
	cmpl	$CYCLES, %r12d
	jb	2b

	/* 39. */
	movl	$133, %eax		/* mknod */
	leaq	meta_path(%rip), %rdi
	movl	$A_DISK, %esi
	movl	$META_DISK, %edx
	DATA_STEP
	syscall
	movl	$9, %ebx
	testq	%rax, %rax
	jnz	data_failed
	movl	$2, %eax		/* open */
	leaq	meta_path(%rip), %rdi
	movl	$O_RDWR, %esi
	DATA_STEP
	syscall
	cmpq	$-ENXIO, %rax
	je	data_done
	testq	%rax, %rax
	js	data_failed
	movq	%rax, %rdi
	movl	$3, %eax		/* close */
	DATA_STEP
	syscall
	movl	$83, %eax		/* mkdir */
	leaq	meta_root(%rip), %rdi
	movl	$0755, %esi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$165, %eax		/* mount */
	leaq	meta_path(%rip), %rdi
	leaq	meta_root(%rip), %rsi
	leaq	ext4_name(%rip), %rdx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$83, %eax		/* mkdir */
	leaq	data_root(%rip), %rdi
	movl	$0755, %esi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$165, %eax		/* mount */
	leaq	meta_root(%rip), %rdi
	leaq	data_root(%rip), %rsi
	leaq	data_name(%rip), %rdx
	xorl	%r10d, %r10d
	leaq	data_options(%rip), %r8
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$2, %eax		/* open */
	leaq	data_root(%rip), %rdi
	movl	$O_DIRECTORY, %esi
	DATA_STEP
	syscall
	testq	%rax, %rax
	js	data_failed
	movq	%rax, data_fd(%rip)
	/* The key, which the folder is encrypted with: the same each time the kernel runs. */
	movl	$16, %eax		/* ioctl */
	movq	data_fd(%rip), %rdi
	movl	$ADD_KEY, %esi
	leaq	add_key(%rip), %rdx
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movq	add_key + 8(%rip), %rax
	movq	%rax, policy + 8(%rip)
	movq	add_key + 16(%rip), %rax
	movq	%rax, policy + 16(%rip)
	movl	$83, %eax		/* mkdir */
	leaq	data_folder(%rip), %rdi
	movl	$0700, %esi
	DATA_STEP
	syscall
	cmpq	$-DATA_EEXIST, %rax
	je	1f
	testq	%rax, %rax
	jnz	data_failed
	movl	$2, %eax		/* open */
	leaq	data_folder(%rip), %rdi
	movl	$O_DIRECTORY, %esi
	DATA_STEP
	syscall
	testq	%rax, %rax
	js	data_failed
	movq	%rax, %r12
	movl	$16, %eax		/* ioctl */
	movq	%r12, %rdi
	movl	$SET_POLICY, %esi
	leaq	policy(%rip), %rdx
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	DATA_STEP
	syscall
1:
	/* What it synced the last time the kernel ran, or what it syncs now for the next. */
	movl	$2, %eax		/* open */
	leaq	kept_path(%rip), %rdi
	movl	$O_RDWR, %esi
	DATA_STEP
	syscall
	movl	$173, %ebx
	cmpq	$-ENOENT, %rax
	je	2f
	testq	%rax, %rax
	js	data_failed
	movq	%rax, %r12
	movl	$17, %eax		/* pread64 */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$(spare_word_end - spare_word), %edx
	movl	$DATA_KEPT_AT, %r10d
	DATA_STEP
	syscall
	cmpq	$(spare_word_end - spare_word), %rax
	jne	data_failed
	movq	%rax, %r15
	leaq	spare_word(%rip), %rsi
	movl	$(spare_word_end - spare_word), %edx
	call	count
	movl	$173, %ebx
	cmpq	$1, %rax
	jne	data_failed
	leaq	survived_line(%rip), %rsi
	movl	$(survived_line_end - survived_line), %edx
	jmp	3f
2:	leaq	kept_path(%rip), %rdi
	DATA_STEP
	call	open_new
	js	data_failed
	movl	$18, %eax		/* pwrite64 */
	movq	%r12, %rdi
	leaq	spare_word(%rip), %rsi
	movl	$(spare_word_end - spare_word), %edx
	movl	$DATA_KEPT_AT, %r10d
	DATA_STEP
	syscall
	cmpq	$(spare_word_end - spare_word), %rax
	jne	data_failed
	movl	$74, %eax		/* fsync */
	movq	%r12, %rdi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	leaq	synced_line(%rip), %rsi
	movl	$(synced_line_end - synced_line), %edx
3:	movl	$1, %eax		/* write */
	movl	$1, %edi
	DATA_STEP
	syscall
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	DATA_STEP
	syscall

	/* 8 MiB written and read again, which the kernel keeps none of. */
	leaq	text(%rip), %rdi
	movabsq	$DATA_PLAIN, %rax
	movl	$(TEXT_SIZE / 8), %ecx
	rep stosq
	leaq	big_path(%rip), %rdi
	DATA_STEP
	call	open_new
	movl	$74, %ebx
	js	data_failed
	xorl	%r13d, %r13d
4:	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	DATA_STEP
	syscall
	cmpq	$TEXT_SIZE, %rax
	jne	data_failed
	incl	%r13d
	cmpl	$DATA_CHUNKS, %r13d
	jb	4b
	movl	$74, %eax		/* fsync */
	movq	%r12, %rdi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	DATA_STEP
	call	free_memory
	movq	%rax, %r14
	movq	%rax, data_free_before(%rip)
	xorl	%r13d, %r13d
5:	movl	$17, %eax		/* pread64 */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	movq	%r13, %r10
	shlq	$16, %r10
	DATA_STEP
	syscall
	movl	$172, %ebx
	cmpq	$TEXT_SIZE, %rax
	jne	data_failed
	incl	%r13d
	cmpl	$DATA_CHUNKS, %r13d
	jb	5b
	DATA_STEP
	call	free_memory
	movq	%rax, data_free_after(%rip)
	call	say_data_free
	movq	data_free_after(%rip), %rax
	subq	%rax, %r14
	cmpq	$(2 << 20), %r14
	jg	data_failed
	movl	$TEXT_SIZE, %r15d
	leaq	plain(%rip), %rsi
	movl	$8, %edx
	call	count
	cmpq	$(TEXT_SIZE / 8), %rax
	jne	data_failed
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	kept_none_line(%rip), %rsi
	movl	$(kept_none_line_end - kept_none_line), %edx
	DATA_STEP
	syscall
	/* A page of it mapped: what is written there is in the file. */
	movl	$PAGE, %esi
	movl	$MAP_SHARED, %r10d
	DATA_STEP
	call	map_file
	movl	$173, %ebx
	js	data_failed
	movabsq	$DATA_PLAIN, %rdx
	cmpq	%rdx, (%rax)
	jne	data_failed
	movabsq	$DATA_MARK, %rdx
	movq	%rdx, 8(%rax)
	movq	%rax, %r13
	movl	$26, %eax		/* msync */
	movq	%r13, %rdi
	movl	$PAGE, %esi
	movl	$4, %edx		/* MS_SYNC */
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$11, %eax		/* munmap */
	movq	%r13, %rdi
	movl	$PAGE, %esi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$17, %eax		/* pread64 */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$16, %edx
	xorl	%r10d, %r10d
	DATA_STEP
	syscall
	cmpq	$16, %rax
	jne	data_failed
	movabsq	$DATA_MARK, %rdx
	cmpq	%rdx, text + 8(%rip)
	jne	data_failed
	/* All of it mapped and read in order: the host is asked for many pages at a time. */
	DATA_STEP
	call	data_reads
	movl	$174, %ebx
	testq	%rax, %rax
	js	data_failed
	movq	%rax, %r14
	movl	$(DATA_CHUNKS * TEXT_SIZE), %esi
	movl	$MAP_SHARED, %r10d
	DATA_STEP
	call	map_file
	js	data_failed
	movq	%rax, %r13
	xorl	%ecx, %ecx
	movabsq	$DATA_PLAIN, %rdx
6:	cmpq	%rdx, (%r13,%rcx)
	jne	data_failed
	addq	$PAGE, %rcx
	cmpq	$(DATA_CHUNKS * TEXT_SIZE), %rcx
	jb	6b
	movl	$11, %eax		/* munmap */
	movq	%r13, %rdi
	movl	$(DATA_CHUNKS * TEXT_SIZE), %esi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	DATA_STEP
	call	data_reads
	subq	%r14, %rax
	jle	data_failed
	cmpq	$(DATA_CHUNKS * TEXT_SIZE / PAGE / 8), %rax
	ja	data_failed
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	ahead_line(%rip), %rsi
	movl	$(ahead_line_end - ahead_line), %edx
	DATA_STEP
	syscall
	/* The host's file of it holds cipher text only. */
	movl	$5, %eax		/* fstat */
	movq	%r12, %rdi
	leaq	about_file(%rip), %rsi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	DATA_STEP
	syscall
	movq	about_file + 8(%rip), %rax
	DATA_STEP
	call	contents_path
	leaq	host_path(%rip), %rdi
	DATA_STEP
	call	read_whole
	movl	$172, %ebx
	js	data_failed
	testq	%r15, %r15
	jz	data_failed
	leaq	plain(%rip), %rsi
	movl	$8, %edx
	call	count
	testq	%rax, %rax
	jnz	data_failed
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	cipher_line(%rip), %rsi
	movl	$(cipher_line_end - cipher_line), %edx
	DATA_STEP
	syscall
	/* A file removed leaves its host's file, empty, for the next of the number. */
	leaq	gone_data_path(%rip), %rdi
	DATA_STEP
	call	open_new
	movl	$173, %ebx
	js	data_failed
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$PAGE, %edx
	DATA_STEP
	syscall
	cmpq	$PAGE, %rax
	jne	data_failed
	movl	$74, %eax		/* fsync */
	movq	%r12, %rdi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$5, %eax		/* fstat */
	movq	%r12, %rdi
	leaq	about_file(%rip), %rsi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	DATA_STEP
	syscall
	movq	about_file + 8(%rip), %rax
	DATA_STEP
	call	contents_path
	movl	$4, %eax		/* stat */
	leaq	host_path(%rip), %rdi
	leaq	about_file(%rip), %rsi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	cmpq	$PAGE, about_file + STAT_SIZE(%rip)
	jne	data_failed
	movl	$87, %eax		/* unlink */
	leaq	gone_data_path(%rip), %rdi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$306, %eax		/* syncfs */
	movq	data_fd(%rip), %rdi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	movl	$4, %eax		/* stat */
	leaq	host_path(%rip), %rdi
	leaq	about_file(%rip), %rsi
	DATA_STEP
	syscall
	testq	%rax, %rax
	jnz	data_failed
	cmpq	$0, about_file + STAT_SIZE(%rip)
	jne	data_failed
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	reused_line(%rip), %rsi
	movl	$(reused_line_end - reused_line), %edx
	DATA_STEP
	syscall
data_done:
	movl	$40, check_now(%rip)
	/*
	 * 40. Two threads, each on a processor of its own, each have the kernel interrupt the other's
	 * processor and wait until it answered. The kernel waits with interrupts on, so each answers
	 * the other while it waits. The checks from here on use the status numbers of the first ones
	 * again, as there are no more, and say which check failed before they end (check_failed).
	 */
	movq	cpus(%rip), %rax
	bsfq	%rax, %rcx
	movl	$1, %edx
	shlq	%cl, %rdx
	movq	%rdx, first_cpu(%rip)
	xorq	%rdx, %rax
	jz	9f			/* one processor: nobody to interrupt */
	bsfq	%rax, %rcx
	movl	$1, %edx
	shlq	%cl, %rdx
	movq	%rdx, second_cpu(%rip)
	movl	$MEMBARRIER, %eax
	movl	$MEMBARRIER_REGISTER, %edi
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	movl	$9, %ebx
	testq	%rax, %rax
	jnz	check_failed
	movl	$56, %eax		/* clone */
	movl	$CLONE_THREADS, %edi
	leaq	stacks + 2 * THREAD_STACK(%rip), %rsi
	xorl	%edx, %edx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	syscall
	testq	%rax, %rax
	jz	barrier_thread
	movl	$10, %ebx
	js	check_failed
	leaq	first_cpu(%rip), %rdx
	call	barriers
	movl	$11, %ebx
	testq	%rax, %rax
	jnz	check_failed
1:	cmpl	$0, barrier_done(%rip)
	jne	2f
	movl	$24, %eax		/* sched_yield */
	syscall
	jmp	1b
2:	movl	$12, %ebx
	cmpl	$1, barrier_done(%rip)
	jne	check_failed
9:
	movl	$41, check_now(%rip)
	/*
	 * 41. Both threads on one processor. The sleeper has the highest priority, so it runs as soon
	 * as it wakes, and the other is in the kernel then, filling its gigabyte.
	 */
	movl	$203, %eax		/* sched_setaffinity */
	xorl	%edi, %edi
	movl	$8, %esi
	leaq	first_cpu(%rip), %rdx
	syscall
	movl	$13, %ebx
	testq	%rax, %rax
	jnz	check_failed
	movl	$133, %eax		/* mknod */
	leaq	zero_path(%rip), %rdi
	movl	$A_CHARACTER_DEVICE, %esi
	movl	$ZERO_DEVICE, %edx
	syscall
	movl	$14, %ebx
	testq	%rax, %rax
	jnz	check_failed
	movl	$2, %eax		/* open, to read */
	leaq	zero_path(%rip), %rdi
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	movl	$15, %ebx
	testq	%rax, %rax
	js	check_failed
	movq	%rax, %r12
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$FILL_PIECE, %esi
	movl	$READ_WRITE, %edx
	movl	$MAP_OWN, %r10d
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$16, %ebx
	cmpq	$-4095, %rax
	jae	check_failed
	movq	%rax, %r13
	/* Every page is there before the filling starts, and every piece is the same mapping. */
	xorl	%ecx, %ecx
1:	movb	$1, (%r13,%rcx)
	addq	$PAGE, %rcx
	cmpq	$FILL_PIECE, %rcx
	jb	1b
	leaq	pieces(%rip), %rdi
	xorl	%ecx, %ecx
2:	movq	%r13, (%rdi)
	movq	$FILL_PIECE, 8(%rdi)
	addq	$16, %rdi
	incl	%ecx
	cmpl	$FILL_PIECES, %ecx
	jb	2b
	movl	$56, %eax		/* clone */
	movl	$CLONE_THREADS, %edi
	leaq	stacks + 3 * THREAD_STACK(%rip), %rsi
	xorl	%edx, %edx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	syscall
	testq	%rax, %rax
	jz	sleeper
	movl	$17, %ebx
	js	check_failed
3:	cmpl	$0, sleeper_ready(%rip)
	jne	4f
	movl	$24, %eax		/* sched_yield */
	syscall
	jmp	3b
4:	movl	$19, %eax		/* readv */
	movq	%r12, %rdi
	leaq	pieces(%rip), %rsi
	movl	$FILL_PIECES, %edx
	syscall
	movq	%rax, %r14
	leaq	ended(%rip), %rsi
	call	now
	movl	$18, %ebx
	cmpq	$(FILL_PIECE * FILL_PIECES), %r14
	jne	check_failed
5:	cmpl	$0, woke(%rip)
	jne	6f
	movl	$24, %eax		/* sched_yield */
	syscall
	jmp	5b
6:	movl	$19, %ebx
	cmpl	$1, woke(%rip)
	jne	check_failed
	/* The sleeper woke before the filling ended. */
	movl	$20, %ebx
	movq	woke_at(%rip), %rax
	cmpq	ended(%rip), %rax
	jl	7f
	jg	check_failed
	movq	woke_at + 8(%rip), %rax
	cmpq	ended + 8(%rip), %rax
	jge	check_failed
7:	movl	$11, %eax		/* munmap */
	movq	%r13, %rdi
	movl	$FILL_PIECE, %esi
	syscall
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$203, %eax		/* sched_setaffinity: every processor again */
	xorl	%edi, %edi
	movl	$8, %esi
	leaq	cpus(%rip), %rdx
	syscall
	movl	$21, %ebx
	testq	%rax, %rax
	jnz	check_failed

	movl	$42, check_now(%rip)
	/*
	 * 42. The waiter's line, written here as it has to read: its call, the call's six
	 * arguments, its stack pointer and the instruction after the call. It is read until the
	 * waiter waits; before, it says the waiter runs.
	 */
	movl	$56, %eax		/* clone */
	movl	$CLONE_THREADS, %edi
	leaq	stacks + 4 * THREAD_STACK(%rip), %rsi
	xorl	%edx, %edx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	syscall
	testq	%rax, %rax
	jz	waiter
	movl	$22, %ebx
	js	check_failed
	movq	%rax, %r12
	leaq	syscall_path(%rip), %rdi
	leaq	proc_prefix(%rip), %rsi
	movl	$(proc_prefix_end - proc_prefix), %ecx
	rep movsb
	movq	%r12, %rax
	movl	$10, %r9d
	call	put_number
	leaq	syscall_suffix(%rip), %rsi
	movl	$(syscall_suffix_end - syscall_suffix), %ecx
	rep movsb
	leaq	expected_line(%rip), %rdi
	leaq	futex_number(%rip), %rsi
	movl	$(futex_number_end - futex_number), %ecx
	rep movsb
	leaq	waiter_word(%rip), %rax
	call	put_hex
	leaq	futex_rest(%rip), %rsi
	movl	$(futex_rest_end - futex_rest), %ecx
	rep movsb
	leaq	stacks + 4 * THREAD_STACK - 16(%rip), %rax
	call	put_hex
	movb	$' ', (%rdi)
	incq	%rdi
	leaq	waited(%rip), %rax
	call	put_hex
	movb	$'\n', (%rdi)
	incq	%rdi
	leaq	expected_line(%rip), %rax
	subq	%rax, %rdi
	movq	%rdi, %r13
5:	leaq	syscall_path(%rip), %rdi
	call	read_whole
	movl	$23, %ebx
	js	check_failed
	cmpb	$'2', text(%rip)
	je	6f
	movl	$24, %eax		/* sched_yield */
	syscall
	jmp	5b
6:	movl	$24, %ebx
	cmpq	%r13, %r15
	jne	check_failed
	leaq	text(%rip), %rsi
	leaq	expected_line(%rip), %rdi
	movq	%r13, %rcx
	repe cmpsb
	jne	check_failed
	movl	$1, waiter_word(%rip)
	movl	$202, %eax		/* futex */
	leaq	waiter_word(%rip), %rdi
	movl	$(FUTEX_WAKE | FUTEX_PRIVATE), %esi
	movl	$1, %edx
	syscall
7:	cmpl	$0, waiter_done(%rip)
	jne	8f
	movl	$24, %eax		/* sched_yield */
	syscall
	jmp	7b
8:

	movl	$43, check_now(%rip)
	/*
	 * 43. The probe has its sample written to a ring of pages that the program maps: a header,
	 * the registers' kind and the three registers, then the size of the stack taken, the stack
	 * and how much of it there was.
	 */
	movl	probe_event(%rip), %eax
	movl	%eax, sample_event(%rip)
	leaq	own_path(%rip), %rax
	movq	%rax, sample_event + 56(%rip)
	leaq	sampled(%rip), %rdi
	call	in_file
	movl	$25, %ebx
	testq	%rax, %rax
	js	check_failed
	movq	%rax, sample_event + 64(%rip)
	movl	$PERF_EVENT_OPEN, %eax
	leaq	sample_event(%rip), %rdi
	xorl	%esi, %esi		/* this thread, on any processor */
	movq	$-1, %rdx
	movq	$-1, %r10
	xorl	%r8d, %r8d
	syscall
	movl	$26, %ebx
	testq	%rax, %rax
	js	check_failed
	movq	%rax, %r12
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$(2 * PAGE), %esi
	movl	$READ_WRITE, %edx
	movl	$MAP_SHARED, %r10d
	movq	%r12, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$27, %ebx
	cmpq	$-4095, %rax
	jae	check_failed
	movq	%rax, %r13
	movabsq	$VALUE, %r14
	movq	%rsp, %r15
	call	sampled
sampled_return:
	movl	$28, %ebx
	cmpq	$SAMPLE_SIZE, MMAP_DATA_HEAD(%r13)
	jb	check_failed
	leaq	PAGE(%r13), %rsi
	cmpl	$PERF_RECORD_SAMPLE, (%rsi)
	jne	check_failed
	cmpw	$SAMPLE_SIZE, 6(%rsi)
	jne	check_failed
	movl	$29, %ebx
	cmpq	$REGS_ABI_64, 8(%rsi)
	jne	check_failed
	leaq	-8(%r15), %rax
	cmpq	%rax, 16(%rsi)
	jne	check_failed
	movl	$30, %ebx
	leaq	sampled(%rip), %rax
	cmpq	%rax, 24(%rsi)
	jne	check_failed
	movabsq	$VALUE, %rax
	cmpq	%rax, 32(%rsi)
	jne	check_failed
	movl	$31, %ebx
	cmpq	$SAMPLE_STACK, 40(%rsi)
	jne	check_failed
	leaq	sampled_return(%rip), %rax
	cmpq	%rax, 48(%rsi)
	jne	check_failed
	movl	$11, %eax		/* munmap */
	movq	%r13, %rdi
	movl	$(2 * PAGE), %esi
	syscall
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall

	movl	$44, check_now(%rip)
	/* 44. Its first four bytes, read alone: the file is larger than this program reads at once. */
	movl	$2, %eax		/* open, to read */
	leaq	btf_path(%rip), %rdi
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	movl	$32, %ebx
	testq	%rax, %rax
	js	check_failed
	movq	%rax, %r12
	xorl	%eax, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$4, %edx
	syscall
	movl	$33, %ebx
	cmpq	$4, %rax
	jne	check_failed
	cmpl	$BTF_MAGIC_AND_VERSION, text(%rip)
	jne	check_failed
	/*
	 * And mapped: the kernel maps its own pages of the description, which the host shows from
	 * the kernel's image file and not from its memory, so the process maps them from the file.
	 */
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$4096, %esi
	movl	$1, %edx		/* PROT_READ */
	movl	$2, %r10d		/* MAP_PRIVATE */
	movq	%r12, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$34, %ebx
	cmpq	$-4095, %rax
	jae	check_failed
	cmpl	$BTF_MAGIC_AND_VERSION, (%rax)
	jne	check_failed
	movq	%rax, %rdi
	movl	$11, %eax		/* munmap */
	movl	$4096, %esi
	syscall
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall

	movl	$45, check_now(%rip)
	/*
	 * 45. The child runs on the program's memory and stack until it has run the program again,
	 * and the program waits until then. The child makes no call of its own: it would write on
	 * the stack the program still has to return on.
	 */
	leaq	began(%rip), %rsi
	call	now
	movl	$PROCESSES, %r12d
	leaq	own_path(%rip), %rax
	movq	%rax, own_arguments(%rip)
	leaq	again(%rip), %rax
	movq	%rax, own_arguments + 8(%rip)
5:	movl	$0, vforked(%rip)
	movl	$58, %eax		/* vfork */
	syscall
	testq	%rax, %rax
	jnz	6f
	movl	$1, vforked(%rip)
	movl	$59, %eax		/* execve */
	leaq	own_path(%rip), %rdi
	leaq	own_arguments(%rip), %rsi
	xorl	%edx, %edx
	syscall
	movl	$60, %eax		/* exit: the child alone, which did not run the program */
	movl	$34, %edi
	syscall
	ud2
6:	movl	$34, %ebx
	js	check_failed
	movl	$35, %ebx
	cmpl	$1, vforked(%rip)
	jne	check_failed
	movq	%rax, %r14
	movl	$0, child_status(%rip)
	call	await
	movl	$36, %ebx
	cmpl	$0x700, %eax
	jne	check_failed
	decl	%r12d
	jnz	5b
	movl	$PROCESSES, %ecx
	leaq	vfork_cost(%rip), %rsi
	movl	$(vfork_cost_end - vfork_cost), %edx
	leaq	vfork_digits_end(%rip), %rdi
	call	say_cost

	movl	$46, check_now(%rip)
	/*
	 * 46. As the kernel starts, no size of large folio is turned on: the app's pages are small
	 * ones. Then those of 64 KiB are, the app's pages are in them, and they are off again.
	 */
	leaq	anon_never(%rip), %rdi
	call	app_work
	movl	$37, %ebx
	testq	%rax, %rax
	js	check_failed
	leaq	mthp_path(%rip), %rdi
	leaq	mthp_always(%rip), %rsi
	movl	$(mthp_always_end - mthp_always), %edx
	call	write_named
	movl	$38, %ebx
	cmpq	$(mthp_always_end - mthp_always), %rax
	jne	check_failed
	leaq	anon_mthp(%rip), %rdi
	call	app_work
	movq	%rax, %r12
	leaq	mthp_path(%rip), %rdi
	leaq	mthp_never(%rip), %rsi
	movl	$(mthp_never_end - mthp_never), %edx
	call	write_named
	movl	$39, %ebx
	testq	%r12, %r12
	js	check_failed
	cmpq	$(mthp_never_end - mthp_never), %rax
	jne	check_failed
	/* Without them no page the app wrote is in a large folio; with them the whole half is. */
	movl	$40, %ebx
	cmpq	$0, anon_never + 24(%rip)
	jne	check_failed
	cmpq	$APP_DENSE_PAGES, anon_mthp + 24(%rip)
	jb	check_failed
	/*
	 * Where processes have memory of their own, the app's pages are in it, or zeros that go
	 * there when written, and none is in the kernel's: not with large folios either.
	 */
	cmpq	$0, anon_mthp + 32(%rip)
	je	1f
	movl	$41, %ebx
	cmpq	$0, anon_never + 16(%rip)
	jne	check_failed
	cmpq	$0, anon_mthp + 16(%rip)
	jne	check_failed
	movq	anon_mthp(%rip), %rax
	addq	anon_mthp + 8(%rip), %rax
	cmpq	$APP_DENSE_PAGES, %rax
	jb	check_failed
1:	leaq	text(%rip), %rdi
	leaq	app_said(%rip), %rsi
	movl	$(app_said_end - app_said), %ecx
	rep movsb
	leaq	anon_never(%rip), %r12
	call	say_whose
	leaq	app_with(%rip), %rsi
	movl	$(app_with_end - app_with), %ecx
	rep movsb
	leaq	anon_mthp(%rip), %r12
	call	say_whose
	movb	$'\n', (%rdi)
	incq	%rdi
	leaq	text(%rip), %rsi
	movq	%rdi, %rdx
	subq	%rsi, %rdx
	movl	$1, %eax		/* write */
	movl	$1, %edi
	syscall

	movl	$47, check_now(%rip)
	/* 47. The child stops itself, and its debugger watches the word it writes next. */
	movl	$57, %eax		/* fork */
	syscall
	testq	%rax, %rax
	jz	watched
	movl	$42, %ebx
	js	check_failed
	movq	%rax, %r14
	call	await
	movl	$43, %ebx
	cmpl	$STOPPED_BY_STOP, %eax
	jne	check_failed
	movl	$POKEUSR, %edi
	movl	$DR(0), %edx
	leaq	watch_word(%rip), %r10
	call	ask
	movl	$44, %ebx
	jnz	check_failed
	movl	$POKEUSR, %edi
	movl	$DR(7), %edx
	movl	$WATCH_WRITE_4, %r10d
	call	ask
	movl	$45, %ebx
	jnz	check_failed
	movl	$PEEKUSR, %edi
	movl	$DR(7), %edx
	leaq	peeked(%rip), %r10
	call	ask
	movl	$46, %ebx
	jnz	check_failed
	cmpq	$WATCH_WRITE_4, peeked(%rip)
	jne	check_failed
	movl	$CONT, %edi
	xorl	%r10d, %r10d
	call	ask
	movl	$47, %ebx
	jnz	check_failed
	call	await
	movl	$48, %ebx
	cmpl	$STOPPED_BY_TRAP, %eax
	jne	check_failed
	/* Right after the write, with breakpoint 0 in DR6. */
	call	look
	movl	$49, %ebx
	jnz	check_failed
	leaq	watch_written(%rip), %rax
	cmpq	%rax, seen_regs + REG_RIP(%rip)
	jne	check_failed
	movl	$PEEKUSR, %edi
	movl	$DR(6), %edx
	leaq	peeked(%rip), %r10
	call	ask
	movl	$50, %ebx
	jnz	check_failed
	movq	peeked(%rip), %rax
	andl	$0xf, %eax
	cmpl	$1, %eax
	jne	check_failed

	movl	$48, check_now(%rip)
	/* 48. Breakpoint 0 off and 1 on, at an instruction the child has not run yet. */
	movl	$POKEUSR, %edi
	movl	$DR(1), %edx
	leaq	watch_run(%rip), %r10
	call	ask
	movl	$51, %ebx
	jnz	check_failed
	movl	$POKEUSR, %edi
	movl	$DR(6), %edx
	xorl	%r10d, %r10d
	call	ask
	movl	$52, %ebx
	jnz	check_failed
	movl	$POKEUSR, %edi
	movl	$DR(7), %edx
	movl	$BREAK_RUN_1, %r10d
	call	ask
	movl	$53, %ebx
	jnz	check_failed
	movl	$CONT, %edi
	xorl	%r10d, %r10d
	call	ask
	movl	$54, %ebx
	jnz	check_failed
	call	await
	movl	$55, %ebx
	cmpl	$STOPPED_BY_TRAP, %eax
	jne	check_failed
	call	look
	movl	$56, %ebx
	jnz	check_failed
	leaq	watch_run(%rip), %rax
	cmpq	%rax, seen_regs + REG_RIP(%rip)
	jne	check_failed
	movl	$PEEKUSR, %edi
	movl	$DR(6), %edx
	leaq	peeked(%rip), %r10
	call	ask
	movl	$57, %ebx
	jnz	check_failed
	movq	peeked(%rip), %rax
	andl	$0xf, %eax
	cmpl	$2, %eax
	jne	check_failed
	/* It goes on past the breakpoint, which it meets once, and ends. */
	movl	$CONT, %edi
	xorl	%r10d, %r10d
	call	ask
	movl	$58, %ebx
	jnz	check_failed
	call	await
	movl	$59, %ebx
	cmpl	$(WATCHED_STATUS << 8), %eax
	jne	check_failed

	movl	$49, check_now(%rip)
	/*
	 * 49. The device of the thirty-fifth check, which is there only when the host gave the
	 * program. Then the program starts again.
	 */
	movl	$2, %eax		/* open */
	leaq	link_path(%rip), %rdi
	movl	$O_RDWR, %esi
	syscall
	cmpq	$-ENOENT, %rax
	je	again_done
	movl	$60, %ebx
	testq	%rax, %rax
	js	check_failed
	movq	%rax, %r13		/* the device, opened before the program went */
	movq	%rax, %rdi
	movl	$16, %eax		/* ioctl */
	movl	$HOSTED_LINK_CONNECT, %esi
	syscall
	movl	$61, %ebx
	testq	%rax, %rax
	js	check_failed
	movq	%rax, %r12
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	link_again(%rip), %rsi
	movl	$8, %edx
	syscall
	movl	$62, %ebx
	cmpq	$8, %rax
	jne	check_failed
	/*
	 * Until the kernel's process hears that the program let the connection go, the program is
	 * still there, and the device says POLLIN. So nothing but POLLHUP is asked for, which poll
	 * always says: it comes however soon the program goes.
	 */
	movl	%r13d, link_wait(%rip)
	movw	$0, link_wait + 4(%rip)
	movl	$7, %eax		/* poll, for as long as it takes */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$-1, %edx
	syscall
	movl	$63, %ebx
	cmpq	$1, %rax
	jne	check_failed
	cmpw	$0x10, link_wait + 6(%rip)	/* POLLHUP: the program went away */
	jne	check_failed
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$3, %eax		/* close */
	movq	%r13, %rdi
	syscall
	movl	$2, %eax		/* open */
	leaq	link_path(%rip), %rdi
	movl	$O_RDWR, %esi
	syscall
	movl	$64, %ebx
	testq	%rax, %rax
	js	check_failed
	movq	%rax, %r13
	movl	%r13d, link_wait(%rip)
	movw	$1, link_wait + 4(%rip)	/* POLLIN */
	movl	$7, %eax		/* poll, for as long as it takes */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$-1, %edx
	syscall
	movl	$65, %ebx
	cmpq	$1, %rax
	jne	check_failed
	cmpw	$1, link_wait + 6(%rip)	/* POLLIN, and no POLLHUP: it listens again */
	jne	check_failed
	/* And it is reached there. */
	movl	$16, %eax		/* ioctl */
	movq	%r13, %rdi
	movl	$HOSTED_LINK_CONNECT, %esi
	syscall
	movl	$66, %ebx
	testq	%rax, %rax
	js	check_failed
	movq	%rax, %r12
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	syscall
	movl	$67, %ebx
	cmpq	$8, %rax
	jne	check_failed
	xorl	%eax, %eax		/* read */
	syscall
	movl	$68, %ebx
	cmpq	$8, %rax
	jne	check_failed
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$3, %eax		/* close */
	movq	%r13, %rdi
	syscall
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	link_back(%rip), %rsi
	movl	$(link_back_end - link_back), %edx
	syscall
again_done:

	movl	$50, check_now(%rip)
	/* 50. The host's memory pressure, and a trigger on it. */
	movl	$2, %eax		/* open */
	leaq	pressure_path(%rip), %rdi
	movl	$O_RDWR, %esi
	syscall
	movl	$70, %ebx
	testq	%rax, %rax
	js	check_failed
	movq	%rax, %r13
	xorl	%eax, %eax		/* read */
	movq	%r13, %rdi
	leaq	pressure_room(%rip), %rsi
	movl	$256, %edx
	syscall
	movl	$71, %ebx
	testq	%rax, %rax
	js	check_failed
	movl	$1, %eax		/* write */
	movq	%r13, %rdi
	leaq	pressure_trigger(%rip), %rsi
	movl	$(pressure_trigger_end - pressure_trigger), %edx
	syscall
	cmpq	$-EOPNOTSUPP, %rax
	je	pressure_done
	movl	$72, %ebx
	cmpq	$(pressure_trigger_end - pressure_trigger), %rax
	jne	check_failed
	/* One trigger for each open file, as Linux's own. */
	movl	$1, %eax		/* write */
	movq	%r13, %rdi
	leaq	pressure_trigger(%rip), %rsi
	movl	$(pressure_trigger_end - pressure_trigger), %edx
	syscall
	movl	$73, %ebx
	cmpq	$-EBUSY, %rax
	jne	check_failed
pressure_done:
	movl	$3, %eax		/* close */
	movq	%r13, %rdi
	syscall

	movl	$51, check_now(%rip)
	/* 51. The host's first render node says which driver it is. */
	movl	$2, %eax		/* open */
	leaq	render_path(%rip), %rdi
	movl	$O_RDWR, %esi
	syscall
	cmpq	$-ENOENT, %rax
	je	render_done
	movl	$74, %ebx
	testq	%rax, %rax
	js	check_failed
	movq	%rax, %r13
	movl	$16, %eax		/* ioctl */
	movq	%r13, %rdi
	movl	$DRM_IOCTL_VERSION, %esi
	leaq	render_version(%rip), %rdx
	syscall
	movl	$75, %ebx
	testq	%rax, %rax
	jnz	check_failed
	/* The name's length: the host's driver has a name. */
	movl	$76, %ebx
	cmpq	$0, render_version + 16(%rip)
	je	check_failed

	movl	$52, check_now(%rip)
	/* 52. The node's device, as the host describes it, is on a bus, where libdrm reads it. */
	movl	$89, %eax		/* readlink */
	leaq	render_subsystem(%rip), %rdi
	leaq	pressure_room(%rip), %rsi
	movl	$256, %edx
	syscall
	movl	$77, %ebx
	testq	%rax, %rax
	jle	check_failed
	movl	$3, %eax		/* close */
	movq	%r13, %rdi
	syscall
render_done:

	movl	$53, check_now(%rip)
	/* 53. A millisecond's sleep, again and again, ends on time. */
	leaq	began(%rip), %rsi
	call	now
	movl	$SLEEPS, %r12d
1:	movl	$35, %eax		/* nanosleep */
	leaq	millisecond(%rip), %rdi
	xorl	%esi, %esi
	syscall
	movl	$78, %ebx
	testq	%rax, %rax
	jnz	check_failed
	decl	%r12d
	jnz	1b
	movl	$SLEEPS, %ecx
	leaq	sleep_cost(%rip), %rsi
	movl	$(sleep_cost_end - sleep_cost), %edx
	leaq	sleep_digits_end(%rip), %rdi
	call	say_cost
	/* say_cost read the clock into `ended`: the whole time, in nanoseconds. */
	movq	ended(%rip), %rax
	subq	began(%rip), %rax
	imulq	$1000000000, %rax, %rax
	addq	ended + 8(%rip), %rax
	subq	began + 8(%rip), %rax
	movl	$79, %ebx
	cmpq	$(SLEEPS * MOST_SLEEP), %rax
	jae	check_failed

	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	line(%rip), %rsi
	movl	$(line_end - line), %edx
	syscall
	movl	$7, %ebx		/* a status no accident gives */
failed:
	movl	$231, %eax		/* exit_group */
	movl	%ebx, %edi
	syscall
	ud2

/*
 * The thirty-ninth check failed: it says at which line of this file, and what the call there
 * returned, then fails with the code in ebx.
 */
/*
 * A check from the fortieth on failed, with the status in ebx. Every status but 7 is an earlier
 * check's already, so it says first which check this was (check_now), and then ends as any.
 */
check_failed:
	movq	%rbx, %r14
	leaq	failure_room(%rip), %rdi
	leaq	check_failure(%rip), %rsi
	movl	$(check_failure_end - check_failure), %ecx
	rep movsb
	movl	check_now(%rip), %eax
	movl	$10, %r9d
	call	put_number
	leaq	check_status(%rip), %rsi
	movl	$(check_status_end - check_status), %ecx
	rep movsb
	movq	%r14, %rax
	movl	$10, %r9d
	call	put_number
	movb	$'\n', (%rdi)
	incq	%rdi
	leaq	failure_room(%rip), %rsi
	movq	%rdi, %rdx
	subq	%rsi, %rdx
	movl	$1, %eax		/* write */
	movl	$1, %edi
	syscall
	movq	%r14, %rbx
	jmp	failed

/* Puts the text from label s to s_end at rdi, and leaves rdi behind it. */
#define PUT(s)	leaq s(%rip), %rsi; movl $(s##_end - s), %ecx; rep movsb

/*
 * The sixth check's token took AT_ONCE_SECONDS or more. This says how long, and for each thread
 * its turns, its longest wait for one, the time the kernel counted it on a processor and its
 * switches, then what each processor did (/proc/stat), and fails with 73.
 *
 * Threads the kernel ran at once each have about the whole time on a processor, each on its own
 * one, and few switches they did not ask for: then the host did not run them at once. Threads
 * the kernel put on fewer processors share one, with a part of the time each and a switch they
 * did not ask for at about every turn, and a processor of /proc/stat stayed idle or busy with
 * something else meanwhile.
 */
not_at_once:
	/* The other threads keep their records before they end: each one's end is waited for. */
	movl	$1, %r12d
1:	cmpq	threads(%rip), %r12
	jae	3f
2:	leaq	turn_ids(%rip), %rdi
	leaq	(%rdi, %r12, 4), %rdi
	movl	(%rdi), %edx
	testl	%edx, %edx
	jz	4f
	movl	$202, %eax		/* futex */
	movl	$FUTEX_WAIT, %esi	/* the kernel's wake at a thread's end is not private */
	xorl	%r10d, %r10d
	syscall
	jmp	2b
4:	incq	%r12
	jmp	1b
	/* The whole time in nanoseconds, to r15, and in time stamp counts, to r14. */
3:	movq	ended(%rip), %r15
	subq	began(%rip), %r15
	imulq	$1000000000, %r15, %r15
	addq	ended + 8(%rip), %r15
	subq	began + 8(%rip), %r15
	movq	ended_count(%rip), %r14
	subq	began_count(%rip), %r14
	jnz	5f
	incq	%r14			/* never a division by 0 */
5:	movl	$10, %r9d
	leaq	turn_room(%rip), %rdi
	PUT(went_round)
	movq	%r15, %rax
	call	put_number
	PUT(went_round_ns)
	movq	%r14, %rax
	call	put_number
	PUT(went_round_counts)
	call	say_turns
	xorl	%r12d, %r12d
6:	cmpq	threads(%rip), %r12
	jae	7f
	movq	%r12, %r13
	shlq	$8, %r13		/* RECORD bytes each */
	leaq	turn_records(%rip), %rax
	addq	%rax, %r13
	leaq	turn_room(%rip), %rdi
	PUT(turn_thread)
	movq	%r12, %rax
	call	put_number
	PUT(turn_processor)
	movl	RECORD_CPU(%r13), %eax
	call	put_number
	PUT(turn_turns)
	movq	RECORD_TURNS(%r13), %rax
	call	put_number
	PUT(turn_longest)
	/* In nanoseconds: no wait is longer than the whole, so the quotient fits. */
	movq	RECORD_LONGEST(%r13), %rax
	cmpq	%r14, %rax
	cmovaq	%r14, %rax
	mulq	%r15
	divq	%r14
	call	put_number
	PUT(turn_ns)
	movq	USAGE_USER(%r13), %rax
	imulq	$1000000, %rax, %rax
	addq	USAGE_USER + 8(%r13), %rax
	call	put_number
	PUT(turn_own)
	movq	USAGE_KERNEL(%r13), %rax
	imulq	$1000000, %rax, %rax
	addq	USAGE_KERNEL + 8(%r13), %rax
	call	put_number
	PUT(turn_kernel)
	movq	USAGE_ASKED(%r13), %rax
	call	put_number
	PUT(turn_asked)
	movq	USAGE_FORCED(%r13), %rax
	call	put_number
	PUT(turn_forced)
	call	say_turns
	incq	%r12
	jmp	6b
	/*
	 * What each processor did since the kernel started, which is mostly this check: the
	 * seventh check mounts /proc only after it.
	 */
7:	movl	$165, %eax		/* mount */
	leaq	proc_name(%rip), %rdi
	leaq	proc_dir(%rip), %rsi
	leaq	proc_name(%rip), %rdx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	syscall
	leaq	stat_path(%rip), %rdi
	call	read_whole
	js	8f
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	text(%rip), %rsi
	movq	%r15, %rdx
	syscall
8:	movl	$73, %ebx
	jmp	failed

/* Writes what is in turn_room up to rdi. */
say_turns:
	leaq	turn_room(%rip), %rsi
	movq	%rdi, %rdx
	subq	%rsi, %rdx
	movl	$1, %eax		/* write */
	movl	$1, %edi
	syscall
	ret

data_failed:
	movq	%rax, %r14
	leaq	failure_room(%rip), %rdi
	leaq	data_failure(%rip), %rsi
	movl	$(data_failure_end - data_failure), %ecx
	rep movsb
	movl	data_step(%rip), %eax
	call	hex
	leaq	data_returned(%rip), %rsi
	movl	$(data_returned_end - data_returned), %ecx
	rep movsb
	movq	%r14, %rax
	negq	%rax
	call	hex
	movb	$'\n', (%rdi)
	incq	%rdi
	leaq	failure_room(%rip), %rsi
	movq	%rdi, %rdx
	subq	%rsi, %rdx
	movl	$1, %eax		/* write */
	movl	$1, %edi
	syscall
	jmp	failed

/*
 * The function of the thirty-third check, each instruction with a probe: those the kernel does
 * itself, those that count from where they are, and those that go elsewhere. rbp has where
 * it copies from and rdi where to. It counts what it did in r12.
 */
probed:
	nopw	(%rax,%rax)
at_1:	leaq	probe_word(%rip), %rdx
at_2:	movl	probe_word(%rip), %esi
at_3:	cmpl	$PROBE_VALUE, %esi
at_4:	jne	not_probed
at_5:	je	at_6
	ud2
at_6:	call	probed_inner
at_7:	call	*probed_to(%rip)
at_8:	addl	$1, probe_word(%rip)
at_9:	movups	probe_word(%rip), %xmm1
at_10:	pushq	%rbp
at_11:	popq	%rsi
at_12:	movl	$5, %ecx
at_13:	rep movsb
at_14:	jmp	at_15
	ud2
at_15:	incl	%r12d
at_16:	ret
not_probed:
	ud2
/* Called in two ways: it finds its way back where a call leaves it. */
probed_inner:
	leaq	at_7(%rip), %rax
	cmpq	%rax, (%rsp)
	je	1f
	leaq	at_8(%rip), %rax
	cmpq	%rax, (%rsp)
	jne	not_probed
1:	incl	%r12d
	ret

/* Has the kernel take a program of BPF's of kind edi that does nothing and says no. */
small_program:
	movl	%edi, small_load(%rip)
	leaq	packet_program_end - 16(%rip), %rax
	movq	%rax, small_load + 8(%rip)
	leaq	packet_license(%rip), %rax
	movq	%rax, small_load + 16(%rip)
	movl	$321, %eax		/* bpf */
	movl	$5, %edi		/* BPF_PROG_LOAD */
	leaq	small_load(%rip), %rsi
	movl	$(small_load_end - small_load), %edx
	syscall
	ret

/*
 * Opens a count of how often this program comes to its instruction at rdi, in the file that the
 * event names. Where the instruction is in the file, the file's own table says.
 */
probe_at:
	call	in_file
	testq	%rax, %rax
	js	1f
	movq	%rax, probe_event + 64(%rip)
	movl	$PERF_EVENT_OPEN, %eax
	leaq	probe_event(%rip), %rdi
	xorl	%esi, %esi		/* this thread, on any processor */
	movq	$-1, %rdx
	movq	$-1, %r10
	xorl	%r8d, %r8d
	syscall
1:	ret

/* Where the instruction at rdi is in this program's file, or -1 when it is in none of it. */
in_file:
	leaq	__ehdr_start(%rip), %rdx
	movq	32(%rdx), %rcx		/* e_phoff */
	addq	%rdx, %rcx
	movzwl	56(%rdx), %esi		/* e_phnum */
1:	cmpl	$1, (%rcx)		/* PT_LOAD */
	jne	2f
	movq	%rdi, %rax
	subq	16(%rcx), %rax		/* p_vaddr */
	jb	2f
	cmpq	32(%rcx), %rax		/* p_filesz */
	jb	3f
2:	addq	$56, %rcx
	decl	%esi
	jnz	1b
	movq	$-1, %rax
	ret
3:	addq	8(%rcx), %rax		/* p_offset */
	ret

/* The forty-third check's function, with a probe at its start. */
sampled:
	nop
	ret

/* What the event of the file edi counted. */
counted:
	xorl	%eax, %eax		/* read */
	leaq	count_read(%rip), %rsi
	movl	$8, %edx
	syscall
	cmpq	$8, %rax
	movq	$-1, %rax
	cmoveq	count_read(%rip), %rax
	ret

/* The nineteenth check's child: it has its maker's mapping of the file at r13. */
mapper:
	movl	$210, %ebx
	cmpb	$'F', (%r13)
	jne	failed
	movb	$'R', 1(%r13)
	movl	$7, %ebx
	jmp	failed

/* The twenty-third check's child runs this program again, to say where its memory is. */
teller:
	movl	$59, %eax		/* execve */
	leaq	own_path(%rip), %rdi
	leaq	own_arguments(%rip), %rsi
	xorl	%edx, %edx
	syscall
	movl	$200, %ebx
	jmp	failed

/*
 * A connection of kind r14 at the address at r15, of which this program has both ends: what it
 * writes to the one it reads from the other.
 */
connected:
	call	a_socket
	movq	%rax, %r12
	movl	$49, %eax		/* bind */
	call	with_address
	movl	$59, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$50, %eax		/* listen */
	movq	%r12, %rdi
	movl	$1, %esi
	syscall
	testq	%rax, %rax
	jnz	failed
	movq	%r12, %r13
	call	a_socket
	movq	%rax, %r12
	movl	$42, %eax		/* connect */
	call	with_address
	movl	$60, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	word(%rip), %rsi
	movl	$(word_end - word), %edx
	syscall
	cmpq	$(word_end - word), %rax
	jne	failed
	movl	$43, %eax		/* accept */
	movq	%r13, %rdi
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	movl	$68, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %rdi
	xorl	%eax, %eax		/* read */
	leaq	text(%rip), %rsi
	movl	$(word_end - word), %edx
	syscall
	cmpq	$(word_end - word), %rax
	jne	failed
	movq	word(%rip), %rax
	cmpq	%rax, text(%rip)
	jne	failed
	movl	$3, %eax		/* close, all three */
	syscall
	movl	$3, %eax
	movq	%r12, %rdi
	syscall
	movl	$3, %eax
	movq	%r13, %rdi
	syscall
	ret

a_socket:
	movl	$41, %eax		/* socket */
	movl	%r14d, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	movl	$57, %ebx
	testq	%rax, %rax
	js	failed
	ret

/* The call eax of socket r12 with the address at r15, which says what kind it is. */
with_address:
	movq	%r12, %rdi
	movq	%r15, %rsi
	movl	$16, %edx
	cmpw	$AF_INET6, (%r15)
	jne	1f
	movl	$28, %edx
1:	syscall
	ret

/* The twenty-sixth check's child runs this program again, from the disk. */
from_disk:
	movl	$59, %eax		/* execve */
	leaq	image_program(%rip), %rdi
	leaq	own_arguments(%rip), %rsi
	xorl	%edx, %edx
	syscall
	movl	$56, %ebx
	jmp	failed

/* A child runs what is at rbx. How it ended goes to eax. */
forked:
	movl	$57, %eax		/* fork */
	syscall
	testq	%rax, %rax
	js	1f
	jz	2f
	movq	%rax, %r14
	jmp	await
1:	ret
2:	jmp	*%rbx

/*
 * The process of the thirty-seventh check. r12 is its socket and r15b the step it is at, which
 * it says when that one fails.
 */
outsider:
	leaq	peer_path(%rip), %rdi
	call	read_whole
	js	far_away			/* the host gave no such address */
	cmpq	$48, %r15
	movb	$'a', %r15b
	jne	not_outside
	leaq	text(%rip), %rsi
	leaq	peer(%rip), %rdi
	movl	$48, %ecx
	rep movsb

	/* Connected, with the other side's address and one of this side. */
	movb	$'b', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r12
	movl	$42, %eax		/* connect */
	movq	%r12, %rdi
	leaq	peer(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movb	$'c', %r15b
	movl	$32, address_length(%rip)
	movl	$52, %eax		/* getpeername */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movq	address(%rip), %rax
	cmpq	peer(%rip), %rax
	jne	not_outside
	movb	$'d', %r15b
	movl	$51, %eax		/* getsockname */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	cmpw	$0, address + 2(%rip)
	je	not_outside
	cmpl	$0, address + 4(%rip)
	je	not_outside
	movb	$'e', %r15b
	movl	$42, %eax		/* connect */
	movq	%r12, %rdi
	leaq	peer(%rip), %rsi
	movl	$16, %edx
	syscall
	cmpq	$-EISCONN, %rax
	jne	not_outside

	/* Much at once, and all of it back. */
	leaq	text(%rip), %rdi
	xorl	%eax, %eax
1:	movl	%eax, (%rdi,%rax,4)
	incl	%eax
	cmpl	$(TEXT_SIZE / 8), %eax
	jb	1b
	movb	$'f', %r15b
	movl	$44, %eax		/* sendto */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$(TEXT_SIZE / 2), %edx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
	syscall
	cmpq	$(TEXT_SIZE / 2), %rax
	jne	not_outside
	movb	$'g', %r15b
	movl	$45, %eax		/* recvfrom */
	movq	%r12, %rdi
	leaq	text + TEXT_SIZE / 2(%rip), %rsi
	movl	$(TEXT_SIZE / 2), %edx
	movl	$0x100, %r10d
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
	syscall
	cmpq	$(TEXT_SIZE / 2), %rax
	jne	not_outside
	leaq	text(%rip), %rdi
	xorl	%eax, %eax
1:	cmpl	%eax, TEXT_SIZE / 2(%rdi,%rax,4)
	jne	not_outside
	incl	%eax
	cmpl	$(TEXT_SIZE / 8), %eax
	jb	1b

	/* A word there and back, again and again, each sent at once. */
	movb	$'h', %r15b
	movl	$54, %eax		/* setsockopt */
	movq	%r12, %rdi
	movl	$6, %esi
	movl	$1, %edx
	leaq	probe_one(%rip), %r10
	movl	$4, %r8d
	syscall
	testq	%rax, %rax
	jnz	not_outside
	leaq	began(%rip), %rsi
	call	now
	movl	$1000, %r13d
1:
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	syscall
	cmpq	$8, %rax
	jne	not_outside
	movl	$0, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	syscall
	cmpq	$8, %rax
	jne	not_outside
	decl	%r13d
	jnz	1b
	movq	%r12, %rbx
	leaq	outside_cost(%rip), %rsi
	movl	$(outside_cost_end - outside_cost), %edx
	leaq	outside_digits_end(%rip), %rdi
	movl	$1000, %ecx
	call	say_cost
	movq	%rbx, %r12

	/* This side sends no more, and what the other side sends still comes, to its end. */
	movb	$'i', %r15b
	movl	$44, %eax		/* sendto */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
	syscall
	cmpq	$8, %rax
	jne	not_outside
	movl	$48, %eax		/* shutdown */
	movq	%r12, %rdi
	movl	$1, %esi
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$45, %eax		/* recvfrom */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$16, %edx
	movl	$0x100, %r10d
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
	syscall
	cmpq	$8, %rax
	jne	not_outside
	movb	$'j', %r15b
	movl	$44, %eax		/* sendto */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	movl	$0x4000, %r10d
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
	syscall
	cmpq	$-EPIPE, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	testq	%rax, %rax
	jnz	not_outside

	/* A socket for both kinds of addresses, which does not wait for the connection. */
	movb	$'k', %r15b
	movw	$AF_INET6, mapped(%rip)
	movw	peer + 2(%rip), %ax
	movw	%ax, mapped + 2(%rip)
	movw	$0xffff, mapped + 18(%rip)
	movl	peer + 4(%rip), %eax
	movl	%eax, mapped + 20(%rip)
	movl	$41, %eax		/* socket */
	movl	$AF_INET6, %edi
	movl	$(SOCK_STREAM | O_NONBLOCK), %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r12
	movl	$42, %eax		/* connect */
	movq	%r12, %rdi
	leaq	mapped(%rip), %rsi
	movl	$28, %edx
	syscall
	testq	%rax, %rax		/* the other side may have answered already */
	jz	1f
	cmpq	$-EINPROGRESS, %rax
	jne	not_outside
1:	movb	$'l', %r15b
	movl	%r12d, link_wait(%rip)
	movw	$4, link_wait + 4(%rip)	/* POLLOUT */
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$10000, %edx
	syscall
	cmpq	$1, %rax
	jne	not_outside
	cmpw	$4, link_wait + 6(%rip)
	jne	not_outside
	movb	$'m', %r15b
	movl	$4, address_length(%rip)
	movl	$55, %eax		/* getsockopt */
	movq	%r12, %rdi
	movl	$1, %esi
	movl	$SO_ERROR, %edx
	leaq	address(%rip), %r10
	leaq	address_length(%rip), %r8
	syscall
	testq	%rax, %rax
	jnz	not_outside
	cmpl	$0, address(%rip)
	jne	not_outside
	movl	$45, %eax		/* recvfrom */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
	syscall
	cmpq	$-EAGAIN, %rax
	jne	not_outside
	movb	$'n', %r15b
	movl	$32, address_length(%rip)
	movl	$52, %eax		/* getpeername */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movq	address + 16(%rip), %rax
	cmpq	mapped + 16(%rip), %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	testq	%rax, %rax
	jnz	not_outside

	/* Nobody is at the second address, and the socket is as good as new after that. */
	movb	$'o', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	movq	%rax, %r12
	movl	$42, %eax		/* connect */
	movq	%r12, %rdi
	leaq	peer + 16(%rip), %rsi
	movl	$16, %edx
	syscall
	cmpq	$-ECONNREFUSED, %rax
	jne	not_outside
	movb	$'p', %r15b
	movl	$42, %eax		/* connect */
	movq	%r12, %rdi
	leaq	peer(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	testq	%rax, %rax
	jnz	not_outside

	/* A datagram there and back: whose it is, and then one of this socket's own in the guest. */
	movb	$'r', %r15b
	call	for_datagrams
	leaq	peer(%rip), %r8
	call	send_word
	jne	not_outside
	movb	$'s', %r15b
	call	take_word
	jne	not_outside
	movq	address(%rip), %rax
	cmpq	peer(%rip), %rax
	jne	not_outside
	movb	$'t', %r15b
	movl	$51, %eax		/* getsockname */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	cmpw	$0, address + 2(%rip)
	je	not_outside
	movl	$0x0100007f, address + 4(%rip)
	leaq	address(%rip), %r8
	call	send_word
	jne	not_outside
	call	take_word
	jne	not_outside
	cmpl	$0x0100007f, address + 4(%rip)
	jne	not_outside

	/* Connected, so that neither says whom it is for. */
	movb	$'u', %r15b
	leaq	peer(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movl	$32, address_length(%rip)
	movl	$51, %eax		/* getsockname */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	cmpl	$0, address + 4(%rip)
	je	not_outside
	movb	$'v', %r15b
	leaq	began(%rip), %rsi
	call	now
	movl	$1000, %r13d
1:	xorl	%r8d, %r8d
	call	send_word
	jne	not_outside
	call	take_word
	jne	not_outside
	decl	%r13d
	jnz	1b
	movq	%r12, %rbx
	leaq	datagram_cost(%rip), %rsi
	movl	$(datagram_cost_end - datagram_cost), %edx
	leaq	datagram_digits_end(%rip), %rdi
	movl	$1000, %ecx
	call	say_cost
	movq	%rbx, %r12

	/* Nobody is at the second address, which the next call hears. */
	movb	$'w', %r15b
	leaq	peer + 16(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	xorl	%r8d, %r8d
	call	send_word
	jne	not_outside
	call	take_word
	cmpq	$-ECONNREFUSED, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	testq	%rax, %rax
	jnz	not_outside

	/*
	 * It listens at a port the kernel chooses, for everybody, and takes datagrams at another that
	 * it has sent none from. r12 is that socket, bp its port, r13 that of who came and r14 that by
	 * which it asks to be called. The one for datagrams is in called_at, with its port.
	 */
	movb	$'A', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r12
	movq	$0, address(%rip)
	movq	$0, address + 8(%rip)
	movw	$AF_INET, address(%rip)
	movl	$49, %eax		/* bind */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$50, %eax		/* listen */
	movq	%r12, %rdi
	movl	$8, %esi
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movb	$'B', %r15b
	movl	$16, address_length(%rip)
	movl	$51, %eax		/* getsockname */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movzwl	address + 2(%rip), %ebp
	testl	%ebp, %ebp
	jz	not_outside
	movb	$'C', %r15b
	movl	%r12d, link_wait(%rip)
	movw	$1, link_wait + 4(%rip)	/* POLLIN */
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside

	movb	$'M', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_DGRAM, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movl	%eax, called_at(%rip)
	movq	$0, address(%rip)
	movw	$AF_INET, address(%rip)
	movl	%eax, %edi
	movl	$49, %eax		/* bind */
	leaq	address(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$16, address_length(%rip)
	movl	$51, %eax		/* getsockname */
	movl	called_at(%rip), %edi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movw	address + 2(%rip), %ax
	testw	%ax, %ax
	jz	not_outside
	movw	%ax, called_at + 4(%rip)

	/* The program of the host that calls back is asked twice, and the second one is waited for. */
	movl	$2, %ebx
2:
	movb	$'D', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r14
	movl	$42, %eax		/* connect */
	movq	%r14, %rdi
	leaq	peer + 32(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movw	%bp, text(%rip)
	movw	called_at + 4(%rip), %ax
	movw	%ax, text + 2(%rip)
	movl	$1, %eax		/* write */
	movq	%r14, %rdi
	leaq	text(%rip), %rsi
	movl	$4, %edx
	syscall
	cmpq	$4, %rax
	jne	not_outside
	movb	$'N', %r15b
	movq	$0, text(%rip)
	movl	$16, address_length(%rip)
	movl	$45, %eax		/* recvfrom */
	movl	called_at(%rip), %edi
	leaq	text(%rip), %rsi
	movl	$16, %edx
	xorl	%r10d, %r10d
	leaq	address(%rip), %r8
	leaq	address_length(%rip), %r9
	syscall
	cmpq	$8, %rax
	jne	not_outside
	movq	called(%rip), %rax
	cmpq	%rax, text(%rip)
	jne	not_outside
	movl	address + 4(%rip), %eax
	cmpl	peer + 4(%rip), %eax
	jne	not_outside
	movb	$'E', %r15b
	cmpl	$1, %ebx
	je	1f
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$10000, %edx
	syscall
	cmpq	$1, %rax
	jne	not_outside
	cmpw	$1, link_wait + 6(%rip)
	jne	not_outside
1:
	movb	$'F', %r15b
	movl	$16, address_length(%rip)
	movl	$43, %eax		/* accept */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r13
	movl	address + 4(%rip), %eax
	cmpl	peer + 4(%rip), %eax
	jne	not_outside
	movb	$'G', %r15b
	movl	$16, address_length(%rip)
	movl	$51, %eax		/* getsockname */
	movq	%r13, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	cmpw	%bp, address + 2(%rip)
	jne	not_outside
	movb	$'H', %r15b
	movl	$45, %eax		/* recvfrom */
	movq	%r13, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	movl	$256, %r10d
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
	syscall
	cmpq	$8, %rax
	jne	not_outside
	movq	called(%rip), %rax
	cmpq	%rax, text(%rip)
	jne	not_outside
	movb	$'I', %r15b
	movl	$1, %eax		/* write */
	movq	%r13, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	syscall
	cmpq	$8, %rax
	jne	not_outside
	movl	$45, %eax		/* recvfrom */
	movq	%r13, %rdi
	leaq	text + 8(%rip), %rsi
	movl	$8, %edx
	movl	$256, %r10d
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
	syscall
	cmpq	$8, %rax
	jne	not_outside
	movq	called(%rip), %rax
	cmpq	%rax, text + 8(%rip)
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r13, %rdi
	syscall
	movl	$3, %eax		/* close */
	movq	%r14, %rdi
	syscall
	decl	%ebx
	jnz	2b

	/* One of its own comes to the same socket, and nobody else is there then. */
	movb	$'J', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r14
	movq	$0, address(%rip)
	movw	$AF_INET, address(%rip)
	movw	%bp, address + 2(%rip)
	movl	$0x0100007f, address + 4(%rip)
	movl	$42, %eax		/* connect */
	movq	%r14, %rdi
	leaq	address(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movb	$'K', %r15b
	movl	$16, address_length(%rip)
	movl	$43, %eax		/* accept */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r13
	cmpl	$0x0100007f, address + 4(%rip)
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r13, %rdi
	syscall
	movl	$3, %eax		/* close */
	movq	%r14, %rdi
	syscall
	movb	$'L', %r15b
	movl	$72, %eax		/* fcntl: F_SETFL */
	movq	%r12, %rdi
	movl	$4, %esi
	movl	$O_NONBLOCK, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$43, %eax		/* accept */
	movq	%r12, %rdi
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	cmpq	$-EAGAIN, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	called_line(%rip), %rsi
	movl	$(called_line_end - called_line), %edx
	syscall

	/* One more connection, which is then ended by who is told of it. */
	movb	$'w', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	movq	%rax, %r12
	leaq	peer(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	call	ask_connections
	leaq	text(%rip), %rbx
1:	movb	$'x', %r15b
	cmpw	$SOCK_DIAG_BY_FAMILY, 4(%rbx)
	jne	not_outside
	cmpb	$1, 17(%rbx)		/* established */
	jne	not_outside
	movw	22(%rbx), %ax		/* the other side's port */
	cmpw	%ax, peer + 2(%rip)
	je	2f
	movl	(%rbx), %eax
	addq	%rax, %rbx
	subq	%rax, %r14
	ja	1b
	jmp	not_outside
2:	leaq	20(%rbx), %rsi
	leaq	connections + 24(%rip), %rdi
	movl	$48, %ecx
	rep movsb
	movw	$SOCK_DESTROY, connections + 4(%rip)
	movw	$5, connections + 6(%rip)	/* with an answer */
	call	ask_connections
	movb	$'y', %r15b
	movslq	text + 16(%rip), %rax
	cmpw	$NLMSG_ERROR, text + 4(%rip)
	jne	not_outside
	testq	%rax, %rax
	jnz	not_outside
	movb	$'z', %r15b
	xorl	%eax, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	syscall
	cmpq	$-ECONNABORTED, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	ended_line(%rip), %rsi
	movl	$(ended_line_end - ended_line), %edx
	syscall

	/* A socket for datagrams that the host connected, found and ended the same way. */
	movb	$'<', %r15b
	call	for_datagrams
	leaq	peer(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	leaq	datagram_connections(%rip), %rsi
	call	ask_about
	leaq	text(%rip), %rbx
1:	movb	$'>', %r15b
	cmpw	$SOCK_DIAG_BY_FAMILY, 4(%rbx)
	jne	not_outside
	movw	22(%rbx), %ax		/* the other side's port */
	cmpw	%ax, peer + 2(%rip)
	je	2f
	movl	(%rbx), %eax
	addq	%rax, %rbx
	subq	%rax, %r14
	ja	1b
	jmp	not_outside
2:	leaq	20(%rbx), %rsi
	leaq	datagram_connections + 24(%rip), %rdi
	movl	$48, %ecx
	rep movsb
	movw	$SOCK_DESTROY, datagram_connections + 4(%rip)
	movw	$5, datagram_connections + 6(%rip)	/* with an answer */
	leaq	datagram_connections(%rip), %rsi
	call	ask_about
	movb	$':', %r15b
	movslq	text + 16(%rip), %rax
	cmpw	$NLMSG_ERROR, text + 4(%rip)
	jne	not_outside
	testq	%rax, %rax
	jnz	not_outside
	movb	$';', %r15b
	xorl	%eax, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	syscall
	cmpq	$-ECONNABORTED, %rax
	jne	not_outside
	/* The host's socket has no other side any more either: nothing goes without an address. */
	movb	$'~', %r15b
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	syscall
	cmpq	$-EDESTADDRREQ, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	datagrams_ended_line(%rip), %rsi
	movl	$(datagrams_ended_line_end - datagrams_ended_line), %edx
	syscall

	/*
	 * An echo request of ICMP to the host's program, as ping sends one without privileges, and
	 * its answer. The guest lets everybody send them, as Android does.
	 */
	movb	$'(', %r15b
	movl	$2, %eax		/* open */
	leaq	ping_groups_path(%rip), %rdi
	movl	$1, %esi		/* O_WRONLY */
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r12
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	ping_groups(%rip), %rsi
	movl	$(ping_groups_end - ping_groups), %edx
	syscall
	cmpq	$(ping_groups_end - ping_groups), %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movb	$')', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_DGRAM, %esi
	movl	$1, %edx		/* IPPROTO_ICMP */
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r12
	movl	peer + 4(%rip), %eax
	movl	%eax, ping_to + 4(%rip)
	movb	$'=', %r15b
	movl	$44, %eax		/* sendto */
	movq	%r12, %rdi
	leaq	echo_request(%rip), %rsi
	movl	$16, %edx
	xorl	%r10d, %r10d
	leaq	ping_to(%rip), %r8
	movl	$16, %r9d
	syscall
	cmpq	$16, %rax
	jne	not_outside
	movb	$'|', %r15b
	movl	%r12d, link_wait(%rip)
	movw	$1, link_wait + 4(%rip)	/* POLLIN */
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$10000, %edx
	syscall
	cmpq	$1, %rax
	jne	not_outside
	movb	$'/', %r15b
	movl	$32, address_length(%rip)
	movl	$45, %eax		/* recvfrom */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$64, %edx
	xorl	%r10d, %r10d
	leaq	address(%rip), %r8
	leaq	address_length(%rip), %r9
	syscall
	cmpq	$16, %rax
	jne	not_outside
	/* An echo reply with the request's number and bytes, from where the request went. */
	movb	$',', %r15b
	cmpw	$0, text(%rip)
	jne	not_outside
	cmpw	$0x0100, text + 6(%rip)
	jne	not_outside
	movq	echo_request + 8(%rip), %rax
	cmpq	%rax, text + 8(%rip)
	jne	not_outside
	movl	peer + 4(%rip), %eax
	cmpl	%eax, address + 4(%rip)
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	echoed_line(%rip), %rsi
	movl	$(echoed_line_end - echoed_line), %edx
	syscall

	/* Another computer, for a host whose container keeps its programs from each other. */
far_away:
	call	see_networks
	call	see_routes
	call	see_rules
	call	see_vpn
	call	ask_names
	call	count_packets
	call	connect_seen
	call	ask_proxy
	call	share_with_host
	leaq	far_path(%rip), %rdi
	call	read_whole
	js	1f
	movb	$'q', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	movq	%rax, %r12
	movl	$42, %eax		/* connect */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	far_line(%rip), %rsi
	movl	$(far_line_end - far_line), %edx
	syscall
	/* A computer that knows the time, asked for it. Either datagram may get lost. */
	movb	$'x', %r15b
	call	for_datagrams
	movl	$5, %r13d
2:	movl	$44, %eax		/* sendto */
	movq	%r12, %rdi
	leaq	what_time(%rip), %rsi
	movl	$WHAT_TIME, %edx
	xorl	%r10d, %r10d
	leaq	text + 16(%rip), %r8
	movl	$16, %r9d
	syscall
	cmpq	$WHAT_TIME, %rax
	jne	not_outside
	movl	%r12d, link_wait(%rip)
	movw	$1, link_wait + 4(%rip)	/* POLLIN */
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$2000, %edx
	syscall
	cmpq	$1, %rax
	je	3f
	decl	%r13d
	jnz	2b
	jmp	not_outside
3:	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	names_line(%rip), %rsi
	movl	$(names_line_end - names_line), %edx
	syscall
1:	movl	$7, %ebx
	jmp	failed

/*
 * Asks for this computer's addresses as a C library does: all there are, and then what the network
 * of the first one that is the host's is called and what it is like. A host on no network has none,
 * and nothing is said then. Others are to reach this computer by that address, so a socket can have
 * it: that is tried only where somebody is there to ask for it.
 */
see_networks:
	movb	$'1', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_NETLINK, %edi
	movl	$SOCK_RAW, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r12
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	which_addresses(%rip), %rsi
	movl	$24, %edx
	syscall
	cmpq	$24, %rax
	jne	not_outside
	xorl	%ebx, %ebx
1:	movb	$'2', %r15b
	xorl	%eax, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	syscall
	testq	%rax, %rax
	jle	not_outside
	movq	%rax, %r14
	leaq	text(%rip), %r13
2:	movzwl	4(%r13), %eax		/* what the message is */
	cmpl	$NLMSG_DONE, %eax
	je	6f
	cmpl	$RTM_NEWADDR, %eax
	jne	not_outside
	testl	%ebx, %ebx
	jnz	5f
	cmpb	$AF_INET, 16(%r13)
	jne	5f
	cmpl	$HOSTS_NETWORKS, 20(%r13)
	jbe	5f
	movl	20(%r13), %ebx
	movl	$24, %ecx
3:	cmpw	$IFA_LOCAL, 2(%r13, %rcx)
	je	4f
	movzwl	(%r13, %rcx), %eax
	addl	$3, %eax
	andl	$-4, %eax
	jz	not_outside
	addl	%eax, %ecx
	cmpl	(%r13), %ecx
	jb	3b
	jmp	not_outside
4:	movl	4(%r13, %rcx), %eax
	movl	%eax, hosts_address(%rip)
5:	movl	(%r13), %eax
	addl	$3, %eax
	andl	$-4, %eax
	addq	%rax, %r13
	subq	%rax, %r14
	ja	2b
	jmp	1b
6:	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	testl	%ebx, %ebx
	jnz	7f
	ret

7:	movb	$'3', %r15b
	call	for_datagrams
	movl	%ebx, network + 16(%rip)
	movl	$SIOCGIFNAME, %esi
	call	ask_network
	cmpb	$0, network(%rip)
	je	not_outside
	movb	$'4', %r15b
	movl	$0, network + 16(%rip)
	movl	$SIOCGIFINDEX, %esi
	call	ask_network
	cmpl	%ebx, network + 16(%rip)
	jne	not_outside
	movb	$'5', %r15b
	movl	$SIOCGIFADDR, %esi
	call	ask_network
	movl	hosts_address(%rip), %eax
	cmpl	%eax, network + 20(%rip)
	jne	not_outside
	movb	$'6', %r15b
	movl	$SIOCGIFFLAGS, %esi
	call	ask_network
	testb	$1, network + 16(%rip)	/* IFF_UP */
	jz	not_outside
	movb	$'i', %r15b
	leaq	text(%rip), %r13
	movq	$TEXT_SIZE, address(%rip)
	movq	%r13, address + 8(%rip)
	movl	$16, %eax		/* ioctl */
	movq	%r12, %rdi
	movl	$SIOCGIFCONF, %esi
	leaq	address(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	hosts_address(%rip), %eax
9:	subl	$40, address(%rip)
	js	not_outside
	cmpl	%eax, 20(%r13)
	je	9f
	addq	$40, %r13
	jmp	9b
9:
	/*
	 * The same network among the kernel's answers to who asks for IPv4's addresses alone, and
	 * for the links, after the kernel's own loopback device. It has a folder in /sys/class/net,
	 * whose ifindex is its number.
	 */
	movb	$'[', %r15b
	leaq	which_v4(%rip), %rsi
	movl	$RTM_NEWADDR, %edx
	call	find_network
	testl	%r8d, %r8d
	jz	not_outside
	movb	$']', %r15b
	leaq	which_links(%rip), %rsi
	movl	$RTM_NEWLINK, %edx
	call	find_network
	testl	%r8d, %r8d
	jz	not_outside
	testl	%r9d, %r9d
	jz	not_outside
	movb	$'{', %r15b
	leaq	class_net_file(%rip), %rdi
	leaq	class_net_path(%rip), %rsi
	movl	$(class_net_path_end - class_net_path), %ecx
	rep movsb
	leaq	network(%rip), %rsi
	movl	$16, %ecx
1:	lodsb
	testb	%al, %al
	jz	2f
	stosb
	loop	1b
2:	leaq	ifindex_name(%rip), %rsi
	movl	$(ifindex_name_end - ifindex_name), %ecx
	rep movsb
	leaq	class_net_file(%rip), %rdi
	call	read_whole
	movb	$'{', %r15b
	js	not_outside
	movb	$'}', %r15b
	leaq	text(%rip), %rsi
	xorl	%eax, %eax
3:	movzbl	(%rsi), %edx
	incq	%rsi
	cmpl	$'\n', %edx
	je	4f
	subl	$'0', %edx
	cmpl	$9, %edx
	ja	not_outside
	imull	$10, %eax, %eax
	addl	%edx, %eax
	jmp	3b
4:	cmpl	%ebx, %eax
	jne	not_outside
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	links_line(%rip), %rsi
	movl	$(links_line_end - links_line), %edx
	syscall
	cmpw	$0, peer(%rip)
	je	8f
	movb	$'7', %r15b
	movq	$0, address(%rip)
	movw	$AF_INET, address(%rip)
	movl	hosts_address(%rip), %eax
	movl	%eax, address + 4(%rip)
	movl	$49, %eax		/* bind */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall

	/*
	 * A group on that network, as programs find other devices by: what is sent to it comes to
	 * its members, and this one is of them.
	 */
	movb	$'8', %r15b
	call	for_datagrams
	movl	$54, %eax		/* setsockopt */
	movq	%r12, %rdi
	xorl	%esi, %esi		/* SOL_IP */
	movl	$IP_ADD_MEMBERSHIP, %edx
	leaq	group + 4(%rip), %r10
	movl	$8, %r8d
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movb	$'9', %r15b
	movq	$0, address(%rip)
	movw	$AF_INET, address(%rip)
	movl	$49, %eax		/* bind */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$16, address_length(%rip)
	movl	$51, %eax		/* getsockname */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	movw	address + 2(%rip), %ax
	movw	%ax, group + 2(%rip)
	movb	$'0', %r15b
	movl	$0x5a5a5a5a, text(%rip)
	leaq	group(%rip), %r8
	call	send_word
	jne	not_outside
	movl	$0, text(%rip)
	movl	%r12d, link_wait(%rip)
	movw	$1, link_wait + 4(%rip)	/* POLLIN */
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$10000, %edx
	syscall
	cmpq	$1, %rax
	jne	not_outside
	call	take_word
	jne	not_outside
	cmpl	$0x5a5a5a5a, text(%rip)
	jne	not_outside
	movl	hosts_address(%rip), %eax
	cmpl	%eax, address + 4(%rip)
	jne	not_outside
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	group_line(%rip), %rsi
	movl	$(group_line_end - group_line), %edx
	syscall
8:	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	networks_line(%rip), %rsi
	movl	$(networks_line_end - networks_line), %edx
	syscall
	ret

/*
 * Routes of the guest's own, to addresses that are nobody's: there is no way to the first and to
 * the third, and the second one's is the loopback device, with 127.0.0.1 as this side's address.
 */
see_routes:
	movb	$'r', %r15b
	leaq	route_closed(%rip), %rsi
	movl	$(route_closed_end - route_closed), %edx
	call	add_route
	leaq	route_open(%rip), %rsi
	movl	$(route_open_end - route_open), %edx
	call	add_route
	leaq	route_closed6(%rip), %rsi
	movl	$(route_closed6_end - route_closed6), %edx
	call	add_route
	movb	$'s', %r15b
	call	for_datagrams
	leaq	closed(%rip), %rsi
	call	connect_datagrams
	cmpq	$-EHOSTUNREACH, %rax
	jne	not_outside
	movb	$'t', %r15b
	leaq	open(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movl	$16, address_length(%rip)
	movl	$51, %eax		/* getsockname */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	cmpl	$0x0100007f, address + 4(%rip)	/* 127.0.0.1 */
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movb	$'u', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	movq	%rax, %r12
	leaq	closed(%rip), %rsi
	call	connect_datagrams
	cmpq	$-EHOSTUNREACH, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movb	$'v', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET6, %edi
	movl	$SOCK_DGRAM, %esi
	xorl	%edx, %edx
	syscall
	movq	%rax, %r12
	movl	$42, %eax		/* connect */
	movq	%r12, %rdi
	leaq	closed6(%rip), %rsi
	movl	$28, %edx
	syscall
	cmpq	$-EHOSTUNREACH, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	routes_line(%rip), %rsi
	movl	$(routes_line_end - routes_line), %edx
	syscall
	ret

/*
 * Rules of the guest's own, as Android's netd has them. One that says a user's programs reach
 * nothing is the program's answer, as the kernel gives it, for IPv4 and IPv6. One that says so of
 * everything no route of the guest took, as netd's last rule does, leaves the way to the host.
 */
see_rules:
	movb	$'%', %r15b
	leaq	rule_closed(%rip), %rsi
	movl	$(rule_closed_end - rule_closed), %edx
	call	add_route
	leaq	rule_closed6(%rip), %rsi
	movl	$(rule_closed6_end - rule_closed6), %edx
	call	add_route
	movb	$'&', %r15b
	call	for_datagrams
	leaq	elsewhere(%rip), %rsi
	call	connect_datagrams
	cmpq	$-ENETUNREACH, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movb	$'*', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET6, %edi
	movl	$SOCK_DGRAM, %esi
	xorl	%edx, %edx
	syscall
	movq	%rax, %r12
	movl	$42, %eax		/* connect */
	movq	%r12, %rdi
	leaq	elsewhere6(%rip), %rsi
	movl	$28, %edx
	syscall
	cmpq	$-ENETUNREACH, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	/* The last rule alone. */
	movb	$'-', %r15b
	leaq	rule_last(%rip), %rsi
	movl	$(rule_last_end - rule_last), %edx
	call	add_route
	movw	$RTM_DELRULE, rule_closed + 4(%rip)
	movw	$5, rule_closed + 6(%rip)	/* with an answer */
	leaq	rule_closed(%rip), %rsi
	movl	$(rule_closed_end - rule_closed), %edx
	call	add_route
	movb	$'@', %r15b
	call	for_datagrams
	leaq	elsewhere(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movb	$'^', %r15b
	movw	$RTM_DELRULE, rule_last + 4(%rip)
	movw	$5, rule_last + 6(%rip)
	leaq	rule_last(%rip), %rsi
	movl	$(rule_last_end - rule_last), %edx
	call	add_route
	movw	$RTM_DELRULE, rule_closed6 + 4(%rip)
	movw	$5, rule_closed6 + 6(%rip)
	leaq	rule_closed6(%rip), %rsi
	movl	$(rule_closed6_end - rule_closed6), %edx
	call	add_route
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	rules_line(%rip), %rsi
	movl	$(rules_line_end - rules_line), %edx
	syscall
	ret

/*
 * A program's VPN, as Android makes one for an app that uses VpnService: a TUN device, a table
 * with the way through it, and a rule that sends there what is not marked as protected. What an
 * app sends is then a packet that the VPN app reads from its file, and what the VPN app writes
 * there comes back to the app. A socket marked as protected, as protect() marks the VPN app's own,
 * goes past the rule to the host. When the file is closed the device is gone, and the way is the
 * host's again. A kernel without TUN has no such device, and this is passed over.
 */
see_vpn:
	movb	$'$', %r15b
	movl	$133, %eax		/* mknod */
	leaq	tun_path(%rip), %rdi
	movl	$(0020000 | 0600), %esi
	movl	$((10 << 8) | 200), %edx
	syscall
	testq	%rax, %rax
	jz	1f
	cmpq	$-EEXIST, %rax
	jne	not_outside
1:	movl	$2, %eax		/* open */
	leaq	tun_path(%rip), %rdi
	movl	$(O_RDWR | O_NONBLOCK), %esi
	syscall
	cmpq	$-ENODEV, %rax
	je	9f
	cmpq	$-ENXIO, %rax
	je	9f
	testq	%rax, %rax
	js	not_outside
	movq	%rax, tun_file(%rip)
	movq	%rax, %rdi
	movl	$16, %eax		/* ioctl */
	movl	$TUNSETIFF, %esi
	leaq	tun_device(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	/* Its address, up, and its number for the route. */
	call	for_datagrams
	movl	$16, %eax		/* ioctl */
	movq	%r12, %rdi
	movl	$SIOCSIFADDR, %esi
	leaq	tun_address(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$16, %eax		/* ioctl */
	movq	%r12, %rdi
	movl	$SIOCSIFFLAGS, %esi
	leaq	tun_up(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$16, %eax		/* ioctl */
	movq	%r12, %rdi
	movl	$SIOCGIFINDEX, %esi
	leaq	tun_device(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	tun_device + 16(%rip), %eax
	movl	%eax, tun_route_device(%rip)
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	leaq	tun_route(%rip), %rsi
	movl	$(tun_route_end - tun_route), %edx
	call	add_route
	leaq	tun_rule(%rip), %rsi
	movl	$(tun_rule_end - tun_rule), %edx
	call	add_route
	leaq	tun_rule_last(%rip), %rsi
	movl	$(tun_rule_last_end - tun_rule_last), %edx
	call	add_route

	/* What the app sends is a packet in the VPN app's file. */
	movb	$'.', %r15b
	call	for_datagrams
	leaq	elsewhere(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movabsq	$0x6e7574206e707676, %rax	/* "vvpn tun" */
	movq	%rax, text(%rip)
	xorl	%r8d, %r8d
	call	send_word
	jne	not_outside
	call	take_packet
	cmpq	$36, %rax		/* IPv4 20, UDP 8, the word 8 */
	jne	not_outside
	cmpb	$0x45, tun_packet(%rip)
	jne	not_outside
	cmpb	$17, tun_packet + 9(%rip)	/* UDP */
	jne	not_outside
	movl	elsewhere + 4(%rip), %eax
	cmpl	%eax, tun_packet + 16(%rip)
	jne	not_outside
	movq	text(%rip), %rax
	cmpq	%rax, tun_packet + 28(%rip)
	jne	not_outside

	/*
	 * The VPN app's answer: the same packet the other way. Swapping the addresses leaves the
	 * header's sum as it was, and a UDP sum of 0 is none.
	 */
	movb	$'?', %r15b
	movl	tun_packet + 12(%rip), %eax
	movl	tun_packet + 16(%rip), %ecx
	movl	%ecx, tun_packet + 12(%rip)
	movl	%eax, tun_packet + 16(%rip)
	rorl	$16, tun_packet + 20(%rip)	/* the ports */
	movw	$0, tun_packet + 26(%rip)
	movl	$1, %eax		/* write */
	movq	tun_file(%rip), %rdi
	leaq	tun_packet(%rip), %rsi
	movl	$36, %edx
	syscall
	cmpq	$36, %rax
	jne	not_outside
	movl	%r12d, link_wait(%rip)
	movw	$1, link_wait + 4(%rip)	/* POLLIN */
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$2000, %edx
	syscall
	cmpq	$1, %rax
	jne	not_outside
	movq	$0, text(%rip)
	call	take_word
	jne	not_outside
	movq	tun_packet + 28(%rip), %rax
	cmpq	%rax, text(%rip)
	jne	not_outside
	movl	elsewhere + 4(%rip), %eax
	cmpl	%eax, address + 4(%rip)
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall

	/* A protected socket goes to the host, and nothing comes into the file. */
	movb	$'_', %r15b
	call	for_datagrams
	movl	$54, %eax		/* setsockopt */
	movq	%r12, %rdi
	movl	$SOL_SOCKET, %esi
	movl	$SO_MARK, %edx
	leaq	protected_mark(%rip), %r10
	movl	$4, %r8d
	syscall
	testq	%rax, %rax
	jnz	not_outside
	leaq	elsewhere(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movabsq	$0x746365746f727070, %rax	/* "pprotect" */
	movq	%rax, text(%rip)
	xorl	%r8d, %r8d
	call	send_word
	jne	not_outside
	call	take_packet
	cmpq	$-EAGAIN, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall

	/* The VPN ends: its device is gone, and the app's way is the host's again. */
	movb	$'"', %r15b
	movl	$3, %eax		/* close */
	movq	tun_file(%rip), %rdi
	syscall
	call	for_datagrams
	movl	$16, %eax		/* ioctl */
	movq	%r12, %rdi
	movl	$SIOCGIFINDEX, %esi
	leaq	tun_device(%rip), %rdx
	syscall
	cmpq	$-ENODEV, %rax
	jne	not_outside
	leaq	elsewhere(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movw	$RTM_DELRULE, tun_rule + 4(%rip)
	movw	$5, tun_rule + 6(%rip)	/* with an answer */
	leaq	tun_rule(%rip), %rsi
	movl	$(tun_rule_end - tun_rule), %edx
	call	add_route
	movw	$RTM_DELRULE, tun_rule_last + 4(%rip)
	movw	$5, tun_rule_last + 6(%rip)	/* with an answer */
	leaq	tun_rule_last(%rip), %rsi
	movl	$(tun_rule_last_end - tun_rule_last), %edx
	call	add_route
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	vpn_line(%rip), %rsi
	movl	$(vpn_line_end - vpn_line), %edx
	syscall
9:	ret

/*
 * Names, which the host's resolver answers: in a datagram, in a stream whose program says that it
 * asks no more, and not where a program of the guest answers them itself.
 */
ask_names:
	/*
	 * As a program picks among addresses: a new datagram socket connected far away at once, only
	 * to learn which address of its own would be used.
	 */
	movb	$'Y', %r15b
	call	for_datagrams
	leaq	far_names(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movb	$'Z', %r15b
	movl	$32, address_length(%rip)
	movl	$51, %eax		/* getsockname */
	movq	%r12, %rdi
	leaq	address(%rip), %rsi
	leaq	address_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	cmpl	$0, address + 4(%rip)
	je	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movb	$'A', %r15b
	call	for_datagrams
	movl	$44, %eax		/* sendto */
	movq	%r12, %rdi
	leaq	question(%rip), %rsi
	movl	$(question_end - question), %edx
	xorl	%r10d, %r10d
	leaq	names_here(%rip), %r8
	movl	$16, %r9d
	syscall
	cmpq	$(question_end - question), %rax
	jne	not_outside
	movl	%r12d, link_wait(%rip)
	movw	$1, link_wait + 4(%rip)	/* POLLIN */
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$30000, %edx
	syscall
	cmpq	$1, %rax
	jne	not_outside
	movb	$'B', %r15b
	movl	$32, address_length(%rip)
	movl	$45, %eax		/* recvfrom */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	xorl	%r10d, %r10d
	leaq	address(%rip), %r8
	leaq	address_length(%rip), %r9
	syscall
	movq	address(%rip), %rcx
	cmpq	names_here(%rip), %rcx
	jne	not_outside
	leaq	text(%rip), %rsi
	call	is_answer
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall

	movb	$'C', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	movq	%rax, %r12
	leaq	names_here(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	question_length(%rip), %rsi
	movl	$(question_end - question_length), %edx
	syscall
	cmpq	$(question_end - question_length), %rax
	jne	not_outside
	movb	$'D', %r15b
	movl	$48, %eax		/* shutdown */
	movq	%r12, %rdi
	movl	$1, %esi		/* SHUT_WR */
	syscall
	testq	%rax, %rax
	jnz	not_outside
	xorl	%ebx, %ebx
1:	xorl	%eax, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	addq	%rbx, %rsi
	movl	$(TEXT_SIZE / 2), %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	jz	2f
	addq	%rax, %rbx
	jmp	1b
2:	movb	$'E', %r15b
	movzwl	text(%rip), %eax
	xchgb	%al, %ah
	addl	$2, %eax
	cmpl	%eax, %ebx
	jne	not_outside
	leaq	-2(%rbx), %rax
	leaq	text + 2(%rip), %rsi
	call	is_answer
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall

	/*
	 * As a resolver asks: a datagram socket connected to the name server, then send and poll
	 * without an address.
	 */
	movb	$'W', %r15b
	call	for_datagrams
	leaq	names_here(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	question(%rip), %rsi
	movl	$(question_end - question), %edx
	syscall
	cmpq	$(question_end - question), %rax
	jne	not_outside
	movb	$'X', %r15b
	movl	%r12d, link_wait(%rip)
	movw	$1, link_wait + 4(%rip)	/* POLLIN */
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$30000, %edx
	syscall
	cmpq	$1, %rax
	jne	not_outside
	xorl	%eax, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	syscall
	leaq	text(%rip), %rsi
	call	is_answer
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	/* Not where a program of the guest's own is asked. */
	movb	$'F', %r15b
	call	for_datagrams
	movq	%r12, %rbx
	movl	$49, %eax		/* bind */
	movq	%r12, %rdi
	leaq	names_here(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	call	for_datagrams
	movl	$0x5a5a5a5a, text(%rip)
	leaq	names_here(%rip), %r8
	call	send_word
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movq	%rbx, %r12
	movl	$0, text(%rip)
	call	take_word
	jne	not_outside
	cmpl	$0x5a5a5a5a, text(%rip)
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	asked_line(%rip), %rsi
	movl	$(asked_line_end - asked_line), %edx
	syscall
	ret

/*
 * The host's proxy, where the guest itself has none: the process of the program that connects
 * finds the way. It refuses one to the host itself, which needs no network to say.
 */
ask_proxy:
	movb	$'S', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r12
	leaq	proxy_here(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movb	$'T', %r15b
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	proxy_request(%rip), %rsi
	movl	$(proxy_request_end - proxy_request), %edx
	syscall
	cmpq	$(proxy_request_end - proxy_request), %rax
	jne	not_outside
	movb	$'U', %r15b
	xorl	%ebx, %ebx
1:	xorl	%eax, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	addq	%rbx, %rsi
	movl	$(TEXT_SIZE / 2), %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	jz	2f
	addq	%rax, %rbx
	cmpq	$(TEXT_SIZE / 2), %rbx
	jb	1b
2:	movb	$'V', %r15b
	cmpq	$(proxy_refused_end - proxy_refused), %rbx
	jb	not_outside
	leaq	text(%rip), %rsi
	leaq	proxy_refused(%rip), %rdi
	movl	$(proxy_refused_end - proxy_refused), %ecx
	repe cmpsb
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	proxy_line(%rip), %rsi
	movl	$(proxy_line_end - proxy_line), %edx
	syscall
	ret

/*
 * The programs of a control group, which are shown a packet for what goes through the host: one
 * that adds up the lengths, keeps the number of the network, and says no when it is told to.
 */
count_packets:
	movb	$'G', %r15b
	movl	$83, %eax		/* mkdir */
	leaq	group_dir(%rip), %rdi
	movl	$0700, %esi
	syscall
	movl	$165, %eax		/* mount */
	leaq	group_type(%rip), %rdi
	leaq	group_dir(%rip), %rsi
	leaq	group_type(%rip), %rdx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$2, %eax		/* open */
	leaq	group_dir(%rip), %rdi
	movl	$O_DIRECTORY, %esi
	syscall
	testq	%rax, %rax
	js	not_outside
	movl	%eax, counter_attach(%rip)
	movb	$'H', %r15b
	movl	$321, %eax		/* bpf */
	xorl	%edi, %edi		/* BPF_MAP_CREATE */
	leaq	counter_map(%rip), %rsi
	movl	$(counter_map_end - counter_map), %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movl	%eax, counter_at(%rip)
	movl	%eax, counter_value(%rip)
	leaq	counter_key(%rip), %rax
	movq	%rax, counter_value + 8(%rip)
	leaq	counted_packets(%rip), %rax
	movq	%rax, counter_value + 16(%rip)
	movb	$'I', %r15b
	leaq	counter_program(%rip), %rax
	movq	%rax, counter_load + 8(%rip)
	leaq	packet_license(%rip), %rax
	movq	%rax, counter_load + 16(%rip)
	movl	$321, %eax		/* bpf */
	movl	$5, %edi		/* BPF_PROG_LOAD */
	leaq	counter_load(%rip), %rsi
	movl	$(counter_load_end - counter_load), %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movl	%eax, counter_attach + 4(%rip)
	movl	$8, %edi		/* BPF_PROG_ATTACH */
	call	for_both_ways

	/* All that goes out and comes in for one question, with its headers. */
	movb	$'J', %r15b
	call	for_datagrams
	call	ask_once
	cmpq	$(question_end - question), %rax
	jne	not_outside
	movl	%r12d, link_wait(%rip)
	movw	$1, link_wait + 4(%rip)	/* POLLIN */
	movl	$7, %eax		/* poll */
	leaq	link_wait(%rip), %rdi
	movl	$1, %esi
	movl	$30000, %edx
	syscall
	cmpq	$1, %rax
	jne	not_outside
	xorl	%eax, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	syscall
	leaq	(question_end - question + 2 * (20 + 8))(%rax), %rbx
	movb	$'K', %r15b
	movl	$1, %edi		/* BPF_MAP_LOOKUP_ELEM */
	call	ask_counter
	movq	counted_packets(%rip), %rax
	cmpq	%rbx, %rax
	jne	not_outside
	movb	$'L', %r15b
	movq	counted_packets + 8(%rip), %rax
	cmpq	$HOSTS_NETWORKS, %rax
	jb	not_outside

	/* And nothing does when it says no. */
	movb	$'M', %r15b
	movq	$1, counted_packets + 16(%rip)
	movl	$2, %edi		/* BPF_MAP_UPDATE_ELEM */
	call	ask_counter
	call	ask_once
	cmpq	$-EPERM, %rax
	jne	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movb	$'N', %r15b
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_STREAM, %esi
	xorl	%edx, %edx
	syscall
	movq	%rax, %r12
	leaq	names_here(%rip), %rsi
	call	connect_datagrams
	cmpq	$-EPERM, %rax
	jne	not_outside
	/* The very same socket may, as soon as it says yes again, and hears what it was not to. */
	movb	$'O', %r15b
	movq	$0, counted_packets + 16(%rip)
	movl	$2, %edi		/* BPF_MAP_UPDATE_ELEM */
	call	ask_counter
	leaq	names_here(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	leaq	question_length(%rip), %rsi
	movl	$(question_end - question_length), %edx
	syscall
	cmpq	$(question_end - question_length), %rax
	jne	not_outside
	movb	$'P', %r15b
	movq	$1, counted_packets + 16(%rip)
	movl	$2, %edi		/* BPF_MAP_UPDATE_ELEM */
	call	ask_counter
	call	read_some
	cmpq	$-EPERM, %rax
	jne	not_outside
	movb	$'Q', %r15b
	movq	$0, counted_packets + 16(%rip)
	movl	$2, %edi		/* BPF_MAP_UPDATE_ELEM */
	call	ask_counter
	call	read_some
	cmpq	$2, %rax
	jl	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movb	$'R', %r15b
	movl	$9, %edi		/* BPF_PROG_DETACH */
	call	for_both_ways
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	packets_line(%rip), %rsi
	movl	$(packets_line_end - packets_line), %edx
	syscall
	ret

/*
 * A program of the control group that sees where datagrams are connected, as Android has one: the
 * kernel's function for it locks the socket itself.
 */
connect_seen:
	movb	$'!', %r15b
	leaq	connect_program(%rip), %rax
	movq	%rax, connect_load + 8(%rip)
	leaq	packet_license(%rip), %rax
	movq	%rax, connect_load + 16(%rip)
	movl	$321, %eax		/* bpf */
	movl	$5, %edi		/* BPF_PROG_LOAD */
	leaq	connect_load(%rip), %rsi
	movl	$(connect_load_end - connect_load), %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movl	%eax, connect_attach + 4(%rip)
	movl	counter_attach(%rip), %eax
	movl	%eax, connect_attach(%rip)
	movl	$321, %eax		/* bpf */
	movl	$8, %edi		/* BPF_PROG_ATTACH */
	leaq	connect_attach(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movb	$'#', %r15b
	call	for_datagrams
	leaq	far_names(%rip), %rsi
	call	connect_datagrams
	jnz	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	movb	$'+', %r15b
	movl	$321, %eax		/* bpf */
	movl	$9, %edi		/* BPF_PROG_DETACH */
	leaq	connect_attach(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$3, %eax		/* close */
	movl	connect_attach + 4(%rip), %edi
	syscall
	ret

/*
 * Memory a connection shares with the host's sensors, a program of the host in the kernel's own
 * process. The number of its device is in /proc/misc, as in the thirty-fifth check.
 */
share_with_host:
	leaq	misc_path(%rip), %rdi
	call	read_whole
	js	9f
	leaq	text(%rip), %rdi
	leaq	(%rdi,%r15), %r13	/* where what was read ends */
	movb	$'%', %r15b
1:	xorl	%edx, %edx
2:	cmpq	%r13, %rdi
	jae	9f			/* the host has no such program */
	movzbl	(%rdi), %eax
	incq	%rdi
	cmpb	$'\n', %al
	je	1b
	subl	$'0', %eax
	cmpl	$9, %eax
	ja	3f
	imull	$10, %edx, %edx
	addl	%eax, %edx
	jmp	2b
3:	cmpl	$0x74736f68, (%rdi)	/* "host" */
	jne	2b
	cmpl	$0x6e65732d, 4(%rdi)	/* "-sen" */
	jne	2b
	cmpl	$0x73726f73, 8(%rdi)	/* "sors" */
	jne	2b
	movl	%edx, %eax		/* the minor number, in two parts */
	andl	$0xff, %eax
	andl	$~0xff, %edx
	shll	$12, %edx
	leal	(10 << 8)(%rax,%rdx), %edx
	movl	$133, %eax		/* mknod */
	leaq	sensors_path(%rip), %rdi
	movl	$(0020000 | 0600), %esi
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movl	$2, %eax		/* open */
	leaq	sensors_path(%rip), %rdi
	movl	$O_RDWR, %esi
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %rbx
	movq	%rax, %rdi
	movl	$16, %eax		/* ioctl */
	movl	$HOSTED_LINK_CONNECT, %esi
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r12
	movl	$3, %eax		/* close, the device */
	movq	%rbx, %rdi
	syscall

	/* Mapped, it reads as zeros, and what is written stays. */
	movb	$'&', %r15b
	call	map_shared
	cmpq	$-4095, %rax
	jae	not_outside
	movq	%rax, %r14
	cmpq	$0, (%r14)
	jne	not_outside
	cmpq	$0, SHARED_SIZE - 8(%r14)
	jne	not_outside
	movabsq	$SHARED_WORD, %rax
	movq	%rax, (%r14)
	movq	%rax, SHARED_SIZE - 8(%r14)

	/* A connection has it once. */
	movb	$'*', %r15b
	call	map_shared
	cmpq	$-EBUSY, %rax
	jne	not_outside

	/* It stays as long as it is mapped, also once the connection is closed. */
	movb	$'=', %r15b
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	testq	%rax, %rax
	jnz	not_outside
	movabsq	$SHARED_WORD, %rax
	cmpq	%rax, (%r14)
	jne	not_outside
	cmpq	%rax, SHARED_SIZE - 8(%r14)
	jne	not_outside
	movl	$11, %eax		/* munmap */
	movq	%r14, %rdi
	movl	$SHARED_SIZE, %esi
	syscall
	testq	%rax, %rax
	jnz	not_outside
9:	ret

/* Maps SHARED_SIZE bytes of the connection r12, shared. rax: where, or the error. */
map_shared:
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$SHARED_SIZE, %esi
	movl	$3, %edx		/* PROT_READ | PROT_WRITE */
	movl	$1, %r10d		/* MAP_SHARED */
	movq	%r12, %r8
	xorl	%r9d, %r9d
	syscall
	ret

/* Does what edi says with the program, for what comes to the group and for what it sends. */
for_both_ways:
	movl	%edi, %ebx
	movl	$0, counter_attach + 8(%rip)	/* BPF_CGROUP_INET_INGRESS */
1:	movl	$321, %eax		/* bpf */
	movl	%ebx, %edi
	leaq	counter_attach(%rip), %rsi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	incl	counter_attach + 8(%rip)	/* and then BPF_CGROUP_INET_EGRESS */
	cmpl	$1, counter_attach + 8(%rip)
	jbe	1b
	ret

/* Reads what the program keeps to `counted_packets`, or writes it from there, as edi says. */
ask_counter:
	movl	$321, %eax		/* bpf */
	leaq	counter_value(%rip), %rsi
	movl	$32, %edx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	ret

/* Sends the question in a datagram. */
ask_once:
	movl	$44, %eax		/* sendto */
	movq	%r12, %rdi
	leaq	question(%rip), %rsi
	movl	$(question_end - question), %edx
	xorl	%r10d, %r10d
	leaq	names_here(%rip), %r8
	movl	$16, %r9d
	syscall
	ret

read_some:
	xorl	%eax, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	syscall
	ret

/* Whether the rax bytes at rsi answer the question, with 127.0.0.1 among what they say. */
is_answer:
	cmpq	$(question_end - question + 4), %rax
	jl	not_outside
	movzwl	question(%rip), %ecx
	cmpw	%cx, (%rsi)
	jne	not_outside
	movb	3(%rsi), %cl
	andb	$0x0f, %cl		/* what went wrong */
	jnz	not_outside
	subq	$4, %rax
1:	cmpl	$0x0100007f, (%rsi, %rax)
	je	2f
	decq	%rax
	jns	1b
	jmp	not_outside
2:	ret

/*
 * Sends the question of rtnetlink at rsi, whose length is its first word, and reads the answer to
 * its end. Each message of it is of the kind edx, with a network's number in the place where
 * ifaddrmsg and ifinfomsg have it. r8d: the number ebx is among them, r9d: the loopback's is.
 */
find_network:
	pushq	%rdx
	movq	%rsi, %r10
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
	movl	$41, %eax		/* socket */
	movl	$AF_NETLINK, %edi
	movl	$SOCK_RAW, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	not_outside
	movq	%rax, %r13
	movl	$1, %eax		/* write */
	movq	%r13, %rdi
	movq	%r10, %rsi
	movl	(%r10), %edx
	syscall
	cmpl	(%r10), %eax
	jne	not_outside
1:	xorl	%eax, %eax		/* read */
	movq	%r13, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	syscall
	testq	%rax, %rax
	jle	not_outside
	movq	%rax, %r14
	leaq	text(%rip), %r10
2:	movzwl	4(%r10), %eax		/* what the message is */
	cmpl	$NLMSG_DONE, %eax
	je	5f
	cmpl	(%rsp), %eax
	jne	not_outside
	movl	20(%r10), %eax		/* ifa_index, ifi_index */
	cmpl	%ebx, %eax
	jne	3f
	movl	$1, %r8d
3:	cmpl	$1, %eax
	jne	4f
	movl	$1, %r9d
4:	movl	(%r10), %eax
	addl	$3, %eax
	andl	$-4, %eax
	jz	not_outside
	addq	%rax, %r10
	subq	%rax, %r14
	ja	2b
	jmp	1b
5:	movl	$3, %eax		/* close */
	movq	%r13, %rdi
	syscall
	popq	%rdx
	ret

/* Asks what `connections` says. The answer goes to `text`, and its length to r14. */
ask_connections:
	leaq	connections(%rip), %rsi
/* Asks what the 72 bytes at rsi say, as above. */
ask_about:
	movq	%rsi, %r10
	movl	$41, %eax		/* socket */
	movl	$AF_NETLINK, %edi
	movl	$SOCK_RAW, %esi
	movl	$4, %edx		/* NETLINK_SOCK_DIAG */
	syscall
	movq	%rax, %r13
	movl	$1, %eax		/* write */
	movq	%r13, %rdi
	movq	%r10, %rsi
	movl	$72, %edx
	syscall
	cmpq	$72, %rax
	jne	not_outside
	xorl	%eax, %eax		/* read */
	movq	%r13, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	syscall
	testq	%rax, %rax
	jle	not_outside
	movq	%rax, %r14
	movl	$3, %eax		/* close */
	movq	%r13, %rdi
	syscall
	ret

/* Has the kernel take the route that the rdx bytes at rsi ask for. */
add_route:
	movq	%rsi, %r13
	movl	%edx, %r14d
	movl	$41, %eax		/* socket */
	movl	$AF_NETLINK, %edi
	movl	$SOCK_RAW, %esi
	xorl	%edx, %edx
	syscall
	movq	%rax, %r12
	movl	$1, %eax		/* write */
	movq	%r12, %rdi
	movq	%r13, %rsi
	movl	%r14d, %edx
	syscall
	cmpq	%r14, %rax
	jne	not_outside
	xorl	%eax, %eax		/* read */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$TEXT_SIZE, %edx
	syscall
	movslq	text + 16(%rip), %rax
	cmpw	$NLMSG_ERROR, text + 4(%rip)
	jne	not_outside
	testq	%rax, %rax
	jnz	not_outside
	movl	$3, %eax		/* close */
	movq	%r12, %rdi
	syscall
	ret

/* Asks the socket r12 what esi is for, of and to `network`. */
ask_network:
	movl	$16, %eax		/* ioctl */
	movq	%r12, %rdi
	leaq	network(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	not_outside
	ret

/* A socket for datagrams goes to r12. */
for_datagrams:
	movl	$41, %eax		/* socket */
	movl	$AF_INET, %edi
	movl	$SOCK_DGRAM, %esi
	xorl	%edx, %edx
	syscall
	movq	%rax, %r12
	ret

/* Connects it to what is at rsi. Not zero: it failed. */
connect_datagrams:
	movl	$42, %eax		/* connect */
	movq	%r12, %rdi
	movl	$16, %edx
	syscall
	testq	%rax, %rax
	ret

/* Sends eight bytes to the address at r8, or to the one it is connected to. Equal: it did. */
send_word:
	movl	$44, %eax
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$8, %edx
	xorl	%r10d, %r10d
	xorl	%r9d, %r9d
	testq	%r8, %r8
	jz	1f
	movl	$16, %r9d
1:	syscall
	cmpq	$8, %rax
	ret

/*
 * Takes the next IPv4 packet from the VPN app's file into `tun_packet`. The device is up for IPv6
 * too, so the kernel may send packets of its own there at any time, such as those that say which
 * groups it listens to. A VPN app gets those as well, and here they are passed over.
 */
take_packet:
	xorl	%eax, %eax		/* read */
	movq	tun_file(%rip), %rdi
	leaq	tun_packet(%rip), %rsi
	movl	$64, %edx
	syscall
	testq	%rax, %rax
	jle	1f
	movb	tun_packet(%rip), %cl
	shrb	$4, %cl
	cmpb	$6, %cl
	je	take_packet
1:	ret

/* Takes a datagram, whose goes to `address`. Equal: it has eight bytes. */
take_word:
	movl	$32, address_length(%rip)
	movl	$45, %eax		/* recvfrom */
	movq	%r12, %rdi
	leaq	text(%rip), %rsi
	movl	$16, %edx
	xorl	%r10d, %r10d
	leaq	address(%rip), %r8
	leaq	address_length(%rip), %r9
	syscall
	cmpq	$8, %rax
	ret
not_outside:
	movb	%r15b, step_failed(%rip)
	negq	%rax			/* the error number, if it was one, in two digits */
	movl	$100, %ecx
	xorl	%edx, %edx
	divq	%rcx
	movl	%edx, %eax
	movl	$10, %ecx
	xorl	%edx, %edx
	divl	%ecx
	addl	$'0', %eax
	addl	$'0', %edx
	movb	%al, error_failed(%rip)
	movb	%dl, error_failed + 1(%rip)
	movl	$1, %eax		/* write */
	movl	$1, %edi
	leaq	step_line(%rip), %rsi
	movl	$(step_line_end - step_line), %edx
	syscall
	movl	$70, %ebx
	jmp	failed

/*
 * The process of the thirty-sixth check. r12 is its userfaultfd, r13 the pages, and r14 the
 * file that says which were written.
 */
bringer:
	movl	$323, %eax		/* userfaultfd */
	movl	$USER_MODE_ONLY, %edi
	syscall
	movl	$96, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r12
	movl	$0xaa, %edi
	movl	$UFFD_FEATURES, %edx
	xorl	%ecx, %ecx
	movl	$UFFDIO_API, %esi
	call	ask_uffd
	movl	$97, %ebx
	jnz	failed
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$(4 * PAGE), %esi
	movl	$READ_WRITE, %edx
	movl	$MAP_OWN, %r10d
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	movl	$98, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r13
	movq	%r13, %rdi
	movl	$(4 * PAGE), %edx
	movl	$(MODE_MISSING | MODE_WP), %ecx
	movl	$UFFDIO_REGISTER, %esi
	call	ask_uffd
	movl	$99, %ebx
	jnz	failed
	/* The kernel has nothing to write to there, and does not wait until it has. */
	movl	$63, %eax		/* uname */
	leaq	PAGE(%r13), %rdi
	syscall
	movl	$100, %ebx
	cmpq	$-EFAULT, %rax
	jne	failed
	/* The program's own code waits. The timer's handler brings the page meanwhile. */
	movl	$BROUGHT, text(%rip)
	leaq	bring_handler(%rip), %rax
	movq	%rax, action(%rip)
	movq	$(SA_SIGINFO | SA_RESTORER), action + 8(%rip)
	leaq	restorer(%rip), %rax
	movq	%rax, action + 16(%rip)
	movl	$SIGALRM, %edi
	call	act
	movl	$110, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$0, seen(%rip)
	call	timer
	testq	%rax, %rax
	jnz	failed
	movl	$118, %ebx
	cmpl	$BROUGHT, (%r13)
	jne	failed
	movl	$119, %ebx
	cmpl	$SIGALRM, seen(%rip)
	jne	failed

	/* The other three are brought as zeros. Two are written before anybody asks. */
	leaq	PAGE(%r13), %rdi
	movl	$(3 * PAGE), %edx
	xorl	%ecx, %ecx
	movl	$UFFDIO_ZEROPAGE, %esi
	call	ask_uffd
	movl	$120, %ebx
	jnz	failed
	movl	$1, (2 * PAGE)(%r13)
	movl	$1, (3 * PAGE)(%r13)
	movq	%r13, %rdi
	movl	$(4 * PAGE), %edx
	movl	$1, %ecx		/* to hear of the next write */
	movl	$UFFDIO_WRITEPROTECT, %esi
	call	ask_uffd
	movl	$127, %ebx
	jnz	failed
	movl	$2, %eax		/* open */
	leaq	pagemap_path(%rip), %rdi
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	movl	$128, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r14
	/* Written by its own code. */
	movl	$2, (2 * PAGE)(%r13)
	call	written
	movl	$129, %ebx
	cmpq	$1, %rax
	jne	failed
	leaq	(2 * PAGE)(%r13), %rax
	cmpq	%rax, regions(%rip)
	jne	failed
	addq	$PAGE, %rax
	cmpq	%rax, regions + 8(%rip)
	jne	failed
	/* It is told once. */
	call	written
	movl	$130, %ebx
	testq	%rax, %rax
	jnz	failed
	/* Written by the kernel, which then waits for nobody. */
	movl	$63, %eax		/* uname */
	leaq	PAGE(%r13), %rdi
	syscall
	movl	$137, %ebx
	testq	%rax, %rax
	jnz	failed
	/* The processor's name, the fifth of its texts of 65 bytes, is "x86_64". */
	movabsq	$0x000034365f363878, %rax
	cmpq	%rax, (PAGE + 4 * 65)(%r13)
	jne	failed
	call	written
	cmpq	$1, %rax
	jne	failed
	leaq	PAGE(%r13), %rax
	cmpq	%rax, regions(%rip)
	jne	failed

	/* Shared memory: the file is r15. Its first page is not there, and its second is. */
	movl	$319, %eax		/* memfd_create */
	leaq	pagemap_name(%rip), %rdi	/* any name */
	xorl	%esi, %esi
	syscall
	movl	$138, %ebx
	testq	%rax, %rax
	js	failed
	movq	%rax, %r15
	movl	$77, %eax		/* ftruncate */
	movq	%r15, %rdi
	movl	$(2 * PAGE), %esi
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$18, %eax		/* pwrite64 */
	movq	%r15, %rdi
	leaq	text(%rip), %rsi
	movl	$4, %edx
	movl	$PAGE, %r10d
	syscall
	cmpq	$4, %rax
	jne	failed
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$(2 * PAGE), %esi
	movl	$READ_WRITE, %edx
	movl	$MAP_SHARED, %r10d
	movq	%r15, %r8
	xorl	%r9d, %r9d
	syscall
	testq	%rax, %rax
	js	failed
	movq	%rax, %r13
	movq	%r13, %rdi
	movl	$(2 * PAGE), %edx
	movl	$(MODE_MISSING | MODE_MINOR), %ecx
	movl	$UFFDIO_REGISTER, %esi
	call	ask_uffd
	jnz	failed
	/* What the program writes to the page of zeros is what is read from the file. */
	movq	%r13, %rdi
	movl	$PAGE, %edx
	xorl	%ecx, %ecx
	movl	$UFFDIO_ZEROPAGE, %esi
	call	ask_uffd
	movl	$139, %ebx
	jnz	failed
	cmpl	$0, (%r13)
	jne	failed
	movl	$BROUGHT, 8(%r13)
	movl	$17, %eax		/* pread64 */
	movq	%r15, %rdi
	leaq	text + 64(%rip), %rsi
	movl	$16, %edx
	xorl	%r10d, %r10d
	syscall
	cmpq	$16, %rax
	jne	failed
	cmpl	$BROUGHT, text + 64 + 8(%rip)
	jne	failed
	leaq	PAGE(%r13), %rdi
	movl	$PAGE, %edx
	xorl	%ecx, %ecx
	movl	$UFFDIO_CONTINUE, %esi
	call	ask_uffd
	movl	$140, %ebx
	jnz	failed
	cmpl	$BROUGHT, PAGE(%r13)
	jne	failed
	movl	$7, %ebx
	jmp	failed

/* The handler that brings the page the code waits for. */
bring_handler:
	movl	%edi, seen(%rip)
	movq	%r13, %rdi
	leaq	text(%rip), %rdx
	movl	$PAGE, %ecx
	movl	$UFFDIO_COPY, %esi
	/* falls through */
/* Asks userfaultfd r12 for esi, with rdi, rdx, rcx and two zeros. Zero when it was done. */
ask_uffd:
	movq	%rdi, asked(%rip)
	movq	%rdx, asked + 8(%rip)
	movq	%rcx, asked + 16(%rip)
	movq	$0, asked + 24(%rip)
	movq	$0, asked + 32(%rip)
	movl	$16, %eax		/* ioctl */
	movq	%r12, %rdi
	leaq	asked(%rip), %rdx
	syscall
	testq	%rax, %rax
	ret

/*
 * How many parts of the four pages at r13 were written since this was last asked, to rax, and
 * the parts to regions. The kernel is to say so of the next write as well.
 */
written:
	movq	%r13, scan + 16(%rip)
	leaq	(4 * PAGE)(%r13), %rax
	movq	%rax, scan + 24(%rip)
	leaq	regions(%rip), %rax
	movq	%rax, scan + 40(%rip)
	movl	$16, %eax		/* ioctl */
	movq	%r14, %rdi
	movl	$PAGEMAP_SCAN, %esi
	leaq	scan(%rip), %rdx
	syscall
	ret

/* The twenty-ninth check's child, which waits until its maker has written the page at r13. */
not_yet:
	xorl	%eax, %eax		/* read */
	movl	family(%rip), %edi
	leaq	text(%rip), %rsi
	movl	$1, %edx
	syscall
	movl	$77, %ebx
	cmpl	$1, (%r13)
	jne	failed
	movl	$60, %eax		/* exit */
	movl	$7, %edi
	syscall

/* The twenty-fourth check's child, whose last call ends it. */
filtered:
	leaq	allowed_here(%rip), %rax
	movl	%eax, allowed_from(%rip)
	leaq	filter(%rip), %rax
	movq	%rax, filter_at(%rip)
	movl	$157, %eax		/* prctl: no new privileges */
	movl	$38, %edi
	movl	$1, %esi
	xorl	%edx, %edx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	syscall
	movl	$25, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$157, %eax		/* prctl: this filter */
	movl	$22, %edi
	movl	$2, %esi
	leaq	filter_length(%rip), %rdx
	syscall
	testq	%rax, %rax
	jnz	failed
	movl	$39, %eax		/* getpid: refused */
	syscall
	movl	$26, %ebx
	cmpq	$-REFUSED, %rax
	jne	failed
	movl	$110, %eax		/* getppid, from where it is allowed */
	syscall
allowed_here:
	movl	$27, %ebx
	testq	%rax, %rax
	jle	failed
	movl	$110, %eax		/* getppid, from elsewhere */
	syscall
	movl	$28, %ebx
	cmpq	$-REFUSED, %rax
	jne	failed
	movl	$99, %eax		/* sysinfo: SIGSYS */
	syscall
	movl	$29, %ebx
	jmp	failed

/* The twenty-fifth check's child shares the page at r13 with its maker. */
sharer:
	movl	$44, %ebx
	cmpb	$'a', (%r13)
	jne	failed
	movb	$'b', (%r13)
	movl	$7, %ebx
	jmp	failed

/* The twentieth check's child goes on in memory that holds no code. */
jumper:
	movl	$13, %eax		/* rt_sigaction: the default */
	movl	$SIGSEGV, %edi
	leaq	no_action(%rip), %rsi
	xorl	%edx, %edx
	movl	$8, %r10d
	syscall
	movl	$20, %ebx
	leaq	text(%rip), %rax
	movw	$0xfeeb, (%rax)		/* if it did: for ever */
	jmp	*%rax

/* The twenty-first check's children read the lost file, and write a page of their own of it. */
lost_reader:
	movl	$20, %ebx
	movb	PIECE(%r13), %al
	jmp	failed
lost_writer:
	movl	$20, %ebx
	movb	$1, (2 * PIECE)(%r15)
	jmp	failed

/* Opens the file named at rdi, new and empty, as r12. */
open_new:
	movl	$2, %eax		/* open */
	movl	$(O_RDWR | O_CREAT | O_TRUNC), %esi
	movl	$0600, %edx
	syscall
	movq	%rax, %r12
	testq	%rax, %rax
	ret

/* Maps the first rsi bytes of file r12, to be read and written, as r10 says. */
map_file:
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$3, %edx
	movq	%r12, %r8
	xorl	%r9d, %r9d
	syscall
	testq	%rax, %rax
	ret

/* The seventeenth check's child: the pages at r13 are its maker's. */
heir:
	call	faults
	movq	%r12, %r15
	leaq	began(%rip), %rsi
	call	now
	movl	$224, %ebx
	movq	%r13, %rax
	movl	$INHERITED, %ecx
1:	cmpq	%rcx, (%rax)
	jne	failed
	addq	$PAGE, %rax
	decl	%ecx
	jnz	1b
	movq	$0, (%r13)
	call	faults
	subq	%r15, %r12
	movl	$225, %ebx
	cmpq	$MOST_FAULTS, %r12
	ja	failed
	movl	$INHERITED, %ecx
	leaq	heir_cost(%rip), %rsi
	movl	$(heir_cost_end - heir_cost), %edx
	leaq	heir_digits_end(%rip), %rdi
	call	say_cost
	movl	$7, %ebx
	jmp	failed

/* The faults this process took so far, to r12. */
faults:
	movl	$98, %eax		/* getrusage */
	xorl	%edi, %edi
	leaq	usage(%rip), %rsi
	syscall
	movq	usage + USAGE_FAULTS(%rip), %r12
	ret

/* A thread the sixth check started takes its turns, then ends, alone. */
thread:
	call	turns
	call	keep_turns
	movl	$60, %eax		/* exit */
	xorl	%edi, %edi
	syscall
	ud2

/* Waits for process r14 to stop or end; its status goes to eax. */
await:
	movl	$61, %eax		/* wait4 */
	movq	%r14, %rdi
	leaq	child_status(%rip), %rsi
	xorl	%edx, %edx
	xorl	%r10d, %r10d
	syscall
	movl	child_status(%rip), %eax
	ret

/*
 * The process of the fifteenth check: on one processor only, where the thread it starts waits
 * until its first thread has ended. The new thread ends the process, with status 7.
 */
leaver:
	movl	$203, %eax		/* sched_setaffinity */
	xorl	%edi, %edi
	movl	$8, %esi
	leaq	one_processor(%rip), %rdx
	syscall
	movl	$203, %ebx
	testq	%rax, %rax
	js	failed
	movl	$56, %eax		/* clone */
	movl	$CLONE_THREADS, %edi
	leaq	stacks + THREAD_STACK(%rip), %rsi
	xorl	%edx, %edx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	syscall
	movl	$204, %ebx
	testq	%rax, %rax
	js	failed
	jz	1f
	movl	$60, %eax		/* exit: this thread alone */
	movl	$5, %edi
	syscall
	ud2
1:	movl	$231, %eax		/* exit_group */
	movl	$7, %edi
	syscall
	ud2

/* Reads the registers of process r14. */
look:
	movl	$GETREGS, %edi
	leaq	seen_regs(%rip), %r10
/* Asks edi of process r14 with rdx and r10. Zero when it was done. */
ask:
	movl	$101, %eax		/* ptrace */
	movq	%r14, %rsi
	syscall
	testq	%rax, %rax
	ret

/* The process the twelfth check traces. */
tracee:
	movl	$101, %eax		/* ptrace */
	movl	$TRACEME, %edi
	syscall
	movl	$171, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$39, %eax		/* getpid */
	syscall
	movl	%eax, %edi
	movl	$62, %eax		/* kill */
	movl	$SIGSTOP, %esi
	syscall
	movl	$1, %r12d
stepped:
	nop
break_at:
	nop
	movq	%xmm0, %rbx
	addl	%r12d, %ebx
	jmp	failed

/*
 * The process the forty-seventh and forty-eighth checks trace: it stops itself, writes the word
 * its debugger watches, runs the instruction it has a breakpoint on, and ends.
 */
watched:
	movl	$101, %eax		/* ptrace */
	movl	$TRACEME, %edi
	syscall
	movl	$60, %ebx
	testq	%rax, %rax
	jnz	failed
	movl	$39, %eax		/* getpid */
	syscall
	movl	%eax, %edi
	movl	$62, %eax		/* kill */
	movl	$SIGSTOP, %esi
	syscall
	movl	$1, watch_word(%rip)
watch_written:
	nop
watch_run:
	movl	$WATCHED_STATUS, %ebx
	jmp	failed

/* The process the eleventh check made. */
child:
	call	whole
	movl	$131, %ebx
	jne	failed
	stmxcsr	control(%rip)
	movl	$132, %ebx
	cmpl	$ROUND_DOWN, control(%rip)
	jne	failed
	xorl	%eax, %eax		/* read */
	movl	family(%rip), %edi
	leaq	byte(%rip), %rsi
	movl	$1, %edx
	syscall
	movl	$133, %ebx
	cmpq	$1, %rax
	jne	failed
	movl	$134, %ebx
	cmpl	$1, own(%rip)
	jne	failed
	movl	$3, own(%rip)
	movl	$110, %eax		/* getppid */
	syscall
	movl	$135, %ebx
	cmpq	$1, %rax
	jne	failed
	movl	$136, %ebx
	cmpl	$3, own(%rip)
	jne	failed
	movl	$CHILD_STATUS, %ebx
	jmp	failed

/* A thread the tenth check started. The first one sleeps until it is woken. */
adder:
	cmpq	$1, %r13
	jne	1f
	movl	$202, %eax		/* futex */
	leaq	gate(%rip), %rdi
	movl	$(FUTEX_WAIT | FUTEX_PRIVATE), %esi
	xorl	%edx, %edx
	xorl	%r10d, %r10d
	syscall
	movl	$114, %ebx
	testq	%rax, %rax
	jnz	failed
1:	call	adds
	movl	$60, %eax		/* exit */
	xorl	%edi, %edi
	syscall
	ud2

/* Adds 1 to the sum 2 * ADDS times, by this code and by the kernel in turn. */
adds:
	movl	$ADDS, %r15d
1:	lock incl	sum(%rip)
	movl	$202, %eax		/* futex */
	leaq	sum(%rip), %rdi
	movl	$(FUTEX_WAKE_OP | FUTEX_PRIVATE), %esi
	xorl	%edx, %edx
	xorl	%r10d, %r10d
	movq	%rdi, %r8
	movl	$FUTEX_ADD_ONE, %r9d
	syscall
	movl	$116, %ebx
	testq	%rax, %rax
	jnz	failed
	decl	%r15d
	jnz	1b
	ret

/*
 * Thread r13's turns: the token's values r13, r13 + threads and so on, each passed on by
 * adding one. Only the thread whose turn it is writes the token. Returns when the token has
 * gone round ROUNDS times, whoever had the last turn, with the turns it had in r9 and its
 * longest wait for one in r10, in time stamp counts. The counter is read, never the kernel
 * asked: rdtsc runs in the thread's own code.
 */
turns:
	movq	threads(%rip), %r11
	imulq	$ROUNDS, %r11, %r8
	movq	%r13, %rcx
	xorl	%r9d, %r9d
	xorl	%r10d, %r10d
1:	cmpq	%r8, %rcx
	jae	3f
	rdtsc
	shlq	$32, %rdx
	orq	%rdx, %rax
	movq	%rax, %rsi		/* when the wait for this turn began */
2:	cmpq	%rcx, token(%rip)
	je	4f
	pause
	jmp	2b
4:	rdtsc
	shlq	$32, %rdx
	orq	%rdx, %rax
	subq	%rsi, %rax
	cmpq	%r10, %rax
	cmovaq	%rax, %r10
	incq	%r9
	leaq	1(%rcx), %rax
	movq	%rax, token(%rip)
	addq	%r11, %rcx
	jmp	1b
3:	cmpq	%r8, token(%rip)
	je	5f
	pause
	jmp	3b
5:	ret

/*
 * Keeps what thread r13 had of its turns (r9 and r10, as `turns` left them) in its record, with
 * what the kernel counted of the thread and the processor it is on now.
 */
keep_turns:
	movq	%r13, %r8
	shlq	$8, %r8			/* RECORD bytes each */
	leaq	turn_records(%rip), %rax
	addq	%rax, %r8
	movq	%r9, RECORD_TURNS(%r8)
	movq	%r10, RECORD_LONGEST(%r8)
	movl	$98, %eax		/* getrusage */
	movl	$RUSAGE_THREAD, %edi
	movq	%r8, %rsi
	syscall
	movl	$309, %eax		/* getcpu */
	leaq	RECORD_CPU(%r8), %rdi
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	ret

/*
 * The fortieth check's second thread: it has the kernel pass the barrier on its processor,
 * and says how that went in barrier_done, 1 when it did.
 */
barrier_thread:
	leaq	second_cpu(%rip), %rdx
	call	barriers
	movl	$1, %ecx
	testq	%rax, %rax
	jz	1f
	movl	$2, %ecx
1:	movl	%ecx, barrier_done(%rip)
	movl	$60, %eax		/* exit: this thread alone */
	xorl	%edi, %edi
	syscall
	ud2

/*
 * Runs on the processor whose mask is at rdx, and has the kernel make every other processor
 * that runs this program pass a barrier, BARRIERS times. 0, or the result that failed.
 */
barriers:
	movl	$203, %eax		/* sched_setaffinity */
	xorl	%edi, %edi
	movl	$8, %esi
	syscall
	testq	%rax, %rax
	jnz	2f
	movl	$BARRIERS, %r9d
1:	movl	$MEMBARRIER, %eax
	movl	$MEMBARRIER_PRIVATE_EXPEDITED, %edi
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	jnz	2f
	decl	%r9d
	jnz	1b
2:	ret

/*
 * The forty-first check's sleeper: of the highest priority, it says it is ready, sleeps two
 * milliseconds and notes when it woke. woke is 1 then, 2 when it could not have its priority.
 */
sleeper:
	movl	$144, %eax		/* sched_setscheduler */
	xorl	%edi, %edi
	movl	$SCHED_FIFO, %esi
	leaq	fifo_priority(%rip), %rdx
	syscall
	movl	$2, %ecx
	testq	%rax, %rax
	jnz	1f
	movl	$1, sleeper_ready(%rip)
	movl	$35, %eax		/* nanosleep */
	leaq	two_milliseconds(%rip), %rdi
	xorl	%esi, %esi
	syscall
	leaq	woke_at(%rip), %rsi
	call	now
	movl	$1, %ecx
1:	movl	%ecx, woke(%rip)
	movl	$1, sleeper_ready(%rip)
	movl	$60, %eax		/* exit: this thread alone */
	xorl	%edi, %edi
	syscall
	ud2

/*
 * The forty-second check's waiter: with two words on its stack, so that its stack pointer is not
 * the one it started with, it waits until waiter_word is no longer 0, and then says so.
 */
waiter:
	pushq	$0
	pushq	$0
	xorl	%edx, %edx
	xorl	%r10d, %r10d
	xorl	%r8d, %r8d
	xorl	%r9d, %r9d
1:	movl	$202, %eax		/* futex */
	leaq	waiter_word(%rip), %rdi
	movl	$(FUTEX_WAIT | FUTEX_PRIVATE), %esi
	syscall
waited:
	cmpl	$0, waiter_word(%rip)
	je	1b
	movl	$1, waiter_done(%rip)
	movl	$60, %eax		/* exit: this thread alone */
	xorl	%edi, %edi
	syscall
	ud2

/* Writes "0x" and rax in hexadecimal at rdi, and leaves rdi behind it. */
put_hex:
	movw	$0x7830, (%rdi)		/* "0x" */
	addq	$2, %rdi
	movl	$16, %r9d
	/* Falls through. */

/* Writes rax in base r9 at rdi, and leaves rdi behind it. */
put_number:
	movq	%rax, %r8
	xorl	%ecx, %ecx
1:	xorl	%edx, %edx		/* how many digits */
	divq	%r9
	incl	%ecx
	testq	%rax, %rax
	jnz	1b
	addq	%rcx, %rdi
	movq	%rdi, %rsi
	movq	%r8, %rax
	leaq	digits(%rip), %r8
2:	xorl	%edx, %edx
	divq	%r9
	movb	(%r8,%rdx), %dl
	decq	%rsi
	movb	%dl, (%rsi)
	decl	%ecx
	jnz	2b
	ret

/* Installs the action for the signal in edi. */
act:
	movl	$13, %eax		/* rt_sigaction */
	leaq	action(%rip), %rsi
	xorl	%edx, %edx
	movl	$8, %r10d
	syscall
	ret

/* Has SIGALRM sent once, a fiftieth of a second from now. */
timer:
	movl	$38, %eax		/* setitimer */
	xorl	%edi, %edi		/* ITIMER_REAL */
	leaq	soon(%rip), %rsi
	xorl	%edx, %edx
	syscall
	ret

/* Equal when the vector register and the kept register still hold the value. */
whole:
	movabsq	$VALUE, %rcx
	movq	%xmm0, %rax
	cmpq	%rcx, %rax
	jne	1f
	cmpq	%rcx, %r12
1:	ret

/*
 * Entered with the signal, its siginfo and its context. It notes which signal it ran for and
 * spoils the registers the program checks: only the frame can bring them back.
 */
handler:
	cmpl	%edi, (%rsi)		/* si_signo */
	jne	1f
	cmpq	$0, CONTEXT_RIP(%rdx)
	je	1f
	movl	%edi, seen(%rip)
1:	pxor	%xmm0, %xmm0
	xorl	%r12d, %r12d
	ret

/*
 * The handler of the fault. It notes the signal only when it runs on the stack for signals
 * and the frame says what happened: a write by user code to NOWHERE. Whatever it finds, it
 * sends the code on past the write, so that a wrong frame is a failed check and not a loop.
 */
fault_handler:
	movq	CONTEXT_RIP(%rdx), %rax
	movq	%rax, fault_was_at(%rip)
	movq	fault_goes_on(%rip), %rax
	movq	%rax, CONTEXT_RIP(%rdx)
	leaq	alternate(%rip), %rax
	cmpq	%rax, %rsp
	jb	1f
	addq	$ALTERNATE_SIZE, %rax
	cmpq	%rax, %rsp
	jae	1f
	cmpq	$NOWHERE, 16(%rsi)	/* si_addr */
	jne	1f
	cmpq	$NOWHERE, CONTEXT_CR2(%rdx)
	jne	1f
	cmpq	$PAGE_FAULT, CONTEXT_TRAPNO(%rdx)
	jne	1f
	cmpq	$WRITE_BY_USER, CONTEXT_ERR(%rdx)
	jne	1f
	movl	%edi, seen(%rip)
1:	pxor	%xmm0, %xmm0
	xorl	%r12d, %r12d
	ret

/*
 * The handler of the timer in the fifth case: it notes the signal as the first handler does,
 * then writes the byte the broken-off read waits for.
 */
pipe_handler:
	cmpl	%edi, (%rsi)		/* si_signo */
	jne	1f
	movl	%edi, seen(%rip)
1:	movl	$1, %eax		/* write */
	movl	pipe + 4(%rip), %edi
	leaq	letter(%rip), %rsi
	movl	$1, %edx
	syscall
	pxor	%xmm0, %xmm0
	xorl	%r12d, %r12d
	ret

restorer:
	movl	$15, %eax		/* rt_sigreturn */
	syscall
	ud2

/* Asks the kernel for the file of the eighteenth check. */
/*
 * Makes the file at made_path, or empties it, and writes the word there. The open file's number
 * is in rax, and the sign flag is set when something failed.
 */
write_made:
	movl	$2, %eax		/* open */
	leaq	made_path(%rip), %rdi
	movl	$(O_RDWR | O_CREAT | O_TRUNC | O_APPEND), %esi
	movl	$0600, %edx
	syscall
	testq	%rax, %rax
	js	1f
	movq	%rax, %r8
	movl	$1, %eax		/* write */
	movq	%r8, %rdi
	leaq	word(%rip), %rsi
	movl	$(word_end - word), %edx
	syscall
	cmpq	$(word_end - word), %rax
	movq	$-1, %rax
	jne	1f
	movq	%r8, %rax
1:	testq	%rax, %rax
	ret

/*
 * The forty-sixth check's app: maps APP_SIZE bytes of memory, writes each page of the first half
 * and each eighth page of the second, as an app's heap is used, and unmaps them. What it added to
 * each count of /proc/hosted_anon goes to the five words at rdi, and the fifth as it reads. rax is
 * negative when something failed.
 */
app_work:
	movq	%rdi, %r13
	leaq	anon_before(%rip), %rdi
	call	read_anon
	cmpq	$ANON_SIZE, %rax
	jne	9f
	movl	$9, %eax		/* mmap */
	xorl	%edi, %edi
	movl	$APP_SIZE, %esi
	movl	$3, %edx		/* PROT_READ | PROT_WRITE */
	movl	$0x22, %r10d		/* MAP_PRIVATE | MAP_ANONYMOUS */
	movq	$-1, %r8
	xorl	%r9d, %r9d
	syscall
	cmpq	$-4095, %rax
	jae	9f
	movq	%rax, %r14
	xorl	%ecx, %ecx
1:	movb	$1, (%r14,%rcx)
	addq	$PAGE, %rcx
	cmpq	$(APP_SIZE / 2), %rcx
	jb	1b
2:	movb	$1, (%r14,%rcx)
	addq	$(8 * PAGE), %rcx
	cmpq	$APP_SIZE, %rcx
	jb	2b
	movq	%r13, %rdi
	call	read_anon
	movq	%rax, %r15
	movl	$11, %eax		/* munmap */
	movq	%r14, %rdi
	movl	$APP_SIZE, %esi
	syscall
	cmpq	$ANON_SIZE, %r15
	jne	9f
	leaq	anon_before(%rip), %rsi
	xorl	%ecx, %ecx
3:	movq	(%rsi,%rcx,8), %rax
	subq	%rax, (%r13,%rcx,8)
	incl	%ecx
	cmpl	$4, %ecx
	jb	3b
	xorl	%eax, %eax
	ret
9:	movq	$-1, %rax
	ret

/* Reads the five words of /proc/hosted_anon to rdi, and leaves how many bytes it read in rax. */
read_anon:
	movq	%rdi, %r8
	movl	$2, %eax		/* open, to read */
	leaq	anon_path(%rip), %rdi
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	1f
	movq	%rax, %r9
	movq	%rax, %rdi
	xorl	%eax, %eax		/* read */
	movq	%r8, %rsi
	movl	$ANON_SIZE, %edx
	syscall
	movq	%rax, %r10
	movl	$3, %eax		/* close */
	movq	%r9, %rdi
	syscall
	movq	%r10, %rax
1:	ret

/* Writes the rdx bytes at rsi to the file named at rdi, and leaves how many it wrote in rax. */
write_named:
	movq	%rsi, %r8
	movq	%rdx, %r9
	movl	$2, %eax		/* open, to write */
	movl	$1, %esi		/* O_WRONLY */
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	1f
	movq	%rax, %r10
	movq	%rax, %rdi
	movl	$1, %eax		/* write */
	movq	%r8, %rsi
	movq	%r9, %rdx
	syscall
	movq	%rax, %r8
	movl	$3, %eax		/* close */
	movq	%r10, %rdi
	syscall
	movq	%r8, %rax
1:	ret

/* Writes at rdi, and leaves rdi behind it, where the app's pages were by the words at r12. */
say_whose:
	movq	(%r12), %rax
	shlq	$2, %rax
	movl	$10, %r9d
	call	put_number
	leaq	whose_own(%rip), %rsi
	movl	$(whose_own_end - whose_own), %ecx
	rep movsb
	movq	8(%r12), %rax
	shlq	$2, %rax
	movl	$10, %r9d
	call	put_number
	leaq	whose_fresh(%rip), %rsi
	movl	$(whose_fresh_end - whose_fresh), %ecx
	rep movsb
	movq	16(%r12), %rax
	shlq	$2, %rax
	movl	$10, %r9d
	call	put_number
	leaq	whose_kernel(%rip), %rsi
	movl	$(whose_kernel_end - whose_kernel), %ecx
	rep movsb
	ret

look_at_word:
	movl	$4, %eax		/* stat */
	leaq	word_path(%rip), %rdi
	leaq	about_file(%rip), %rsi
	syscall
	ret

/* The time now, to the timespec at rsi. */
now:
	movl	$228, %eax		/* clock_gettime */
	movl	$CLOCK_MONOTONIC, %edi
	syscall
	ret

/*
 * Writes the rdx bytes at rsi, with the nanoseconds since `began` over rcx in the digits that
 * end at rdi.
 */
say_cost:
	movq	%rsi, %r13
	movq	%rdx, %r14
	movq	%rdi, %r15
	movq	%rcx, %r12
	leaq	ended(%rip), %rsi
	call	now
	movq	ended(%rip), %rax
	subq	began(%rip), %rax
	imulq	$1000000000, %rax, %rax
	addq	ended + 8(%rip), %rax
	subq	began + 8(%rip), %rax
	xorl	%edx, %edx
	divq	%r12
	movl	$10, %ecx
1:	xorl	%edx, %edx
	divq	%rcx
	addl	$'0', %edx
	decq	%r15
	movb	%dl, (%r15)
	testq	%rax, %rax
	jnz	1b
	movl	$1, %eax		/* write */
	movl	$1, %edi
	movq	%r13, %rsi
	movq	%r14, %rdx
	syscall
	ret

/*
 * Reads the file named at rdi into text, as far as that has room, and leaves the number of
 * bytes in r15. Negative when the file could not be read.
 */
read_whole:
	movl	$2, %eax		/* open, to read */
	xorl	%esi, %esi
	xorl	%edx, %edx
	syscall
	testq	%rax, %rax
	js	2f
	movq	%rax, %r8
	xorl	%r15d, %r15d
1:	xorl	%eax, %eax		/* read */
	movq	%r8, %rdi
	leaq	text(%rip), %rsi
	addq	%r15, %rsi
	movl	$TEXT_SIZE, %edx
	subq	%r15, %rdx
	syscall
	testq	%rax, %rax
	js	2f
	jz	3f
	addq	%rax, %r15
	jmp	1b
3:	movl	$3, %eax		/* close */
	movq	%r8, %rdi
	syscall
	testq	%rax, %rax
2:	ret

/*
 * How many times hosted_data has read from the host's files, as /proc/self/mountstats says, in
 * rax; negative when it does not say. Leaves what it read in text.
 */
data_reads:
	leaq	mountstats_path(%rip), %rdi
	call	read_whole
	js	3f
	leaq	text(%rip), %rdi
	leaq	(%rdi,%r15), %r8
	subq	$(reads_word_end - reads_word), %r8
1:	cmpq	%r8, %rdi
	ja	3f
	movq	%rdi, %r9
	leaq	reads_word(%rip), %rsi
	movl	$(reads_word_end - reads_word), %ecx
	repe cmpsb
	je	2f
	leaq	1(%r9), %rdi
	jmp	1b
2:	xorl	%eax, %eax
	leaq	text(%rip), %r8
	addq	%r15, %r8
4:	cmpq	%r8, %rdi
	jae	5f
	movzbl	(%rdi), %ecx
	subl	$'0', %ecx
	cmpl	$9, %ecx
	ja	5f
	imulq	$10, %rax
	addq	%rcx, %rax
	incq	%rdi
	jmp	4b
5:	ret
3:	movq	$-1, %rax
	ret

/* The kernel's free memory in bytes, in rax. */
free_memory:
	movl	$99, %eax		/* sysinfo */
	leaq	usage(%rip), %rdi
	syscall
	movq	usage + 40(%rip), %rax	/* freeram */
	movl	usage + 104(%rip), %ecx	/* mem_unit */
	imulq	%rcx, %rax
	ret

/* The path in host_path of the host's file that holds what the file of inode rax holds. */
contents_path:
	leaq	host_path(%rip), %rdi
	leaq	contents_dir(%rip), %rsi
1:	movb	(%rsi), %cl
	testb	%cl, %cl
	jz	2f
	movb	%cl, (%rdi)
	incq	%rsi
	incq	%rdi
	jmp	1b
2:	movq	%rax, %r8
	shrq	$12, %rax
	call	hex
	movb	$'/', (%rdi)
	incq	%rdi
	movq	%r8, %rax
	call	hex
	movb	$0, (%rdi)
	ret

/* Writes rax in hexadecimal at rdi, and leaves rdi after it. */
hex:
	leaq	hex_room + 16(%rip), %rsi
	movq	%rsi, %r9
	leaq	hex_digits(%rip), %r10
1:	movl	%eax, %ecx
	andl	$15, %ecx
	movb	(%r10,%rcx), %cl
	decq	%rsi
	movb	%cl, (%rsi)
	shrq	$4, %rax
	jnz	1b
2:	movb	(%rsi), %cl
	movb	%cl, (%rdi)
	incq	%rsi
	incq	%rdi
	cmpq	%r9, %rsi
	jb	2b
	ret


/* Says the free memory before and after /data read 8 MiB, and how much less it may be after. */
say_data_free:
	leaq	failure_room(%rip), %rdi
	leaq	data_free_text(%rip), %rsi
	movl	$(data_free_text_end - data_free_text), %ecx
	rep movsb
	movq	data_free_before(%rip), %rax
	call	hex
	leaq	data_free_then(%rip), %rsi
	movl	$(data_free_then_end - data_free_then), %ecx
	rep movsb
	movq	data_free_after(%rip), %rax
	call	hex
	leaq	data_free_limit(%rip), %rsi
	movl	$(data_free_limit_end - data_free_limit), %ecx
	rep movsb
	leaq	failure_room(%rip), %rsi
	movq	%rdi, %rdx
	subq	%rsi, %rdx
	movl	$1, %eax		/* write */
	movl	$1, %edi
	syscall
	ret

/* How many times the rdx bytes at rsi are in the r15 bytes read into text. */
count:
	xorl	%eax, %eax
	leaq	text(%rip), %rdi
	leaq	(%rdi,%r15), %r8
	subq	%rdx, %r8		/* the last place a match can start */
1:	cmpq	%r8, %rdi
	ja	4f
	xorl	%ecx, %ecx
2:	cmpq	%rdx, %rcx
	je	3f
	movb	(%rdi,%rcx), %r9b
	cmpb	(%rsi,%rcx), %r9b
	jne	5f
	incq	%rcx
	jmp	2b
3:	incq	%rax
5:	incq	%rdi
	jmp	1b
4:	ret

	.data
/*
 * The twenty-fourth check's filter, in the kernel's instructions for them: what to do, how many
 * to pass over if it is so and if it is not, and a number.
 */
	.balign	8
filter:
	.short	0x20; .byte 0, 0; .long 4			/* the calls' convention */
	.short	0x15; .byte 1, 0; .long X86_64_CALLS
	.short	0x06; .byte 0, 0; .long SECCOMP_KILL
	.short	0x20; .byte 0, 0; .long 0			/* the call's number */
	.short	0x15; .byte 5, 0; .long 39			/* getpid */
	.short	0x15; .byte 5, 0; .long 99			/* sysinfo */
	.short	0x15; .byte 1, 0; .long 110			/* getppid */
	.short	0x06; .byte 0, 0; .long SECCOMP_ALLOW
	.short	0x20; .byte 0, 0; .long 8			/* where it was made */
	.short	0x15; .byte 2, 0
allowed_from:
	.long	0
	.short	0x06; .byte 0, 0; .long SECCOMP_ERRNO + REFUSED
	.short	0x06; .byte 0, 0; .long SECCOMP_TRAP
	.short	0x06; .byte 0, 0; .long SECCOMP_ALLOW
filter_end:
	.balign	8
filter_length:
	.short	(filter_end - filter) / 8
	.balign	8
filter_at:
	.quad	0

/*
 * The thirty-first check's program, in BPF's instructions: what to do, the registers (the source
 * in the high half), an offset and a number. Then what the kernel is asked to load, and to tell.
 */
	.balign	8
packet_program:
	.byte	0x61, 0x12; .short 76; .long 0		/* r2 = where the packet begins */
	.byte	0x61, 0x13; .short 80; .long 0		/* r3 = where it ends */
	.byte	0xbf, 0x24; .short 0; .long 0		/* r4 = r2 */
	.byte	0x07, 0x04; .short 0; .long 34		/* r4 += 34 */
	.byte	0x2d, 0x34; .short 1; .long 0		/* if r4 > r3, pass over one */
	.byte	0x61, 0x20; .short 28; .long 0		/* r0 = the four bytes at r2 + 28 */
	.byte	0xb7, 0x00; .short 0; .long 0		/* r0 = 0 */
	.byte	0x95, 0x00; .short 0; .long 0		/* the end */
packet_program_end:
large_map:
	.long	1			/* BPF_MAP_TYPE_HASH */
	.long	4			/* key_size */
	.long	LARGE_SIZE		/* value_size */
	.long	LARGE_ELEMENTS		/* max_entries */
	.long	1			/* BPF_F_NO_PREALLOC */
large_map_end:
	.balign	8
large_put:
	.quad	0			/* map_fd */
	.quad	0			/* key */
	.quad	0			/* value */
	.quad	0			/* BPF_ANY */
large_key:
	.long	0
	.balign	8
packet_load:
	.long	3					/* BPF_PROG_TYPE_SCHED_CLS */
	.long	(packet_program_end - packet_program) / 8
	.quad	0, 0					/* the program, its license */
	.skip	24
packet_load_end:
packet_ask:
	.long	0, 24					/* the program, the length of what is told */
	.quad	0
packet_told:
	.skip	24

/*
 * The thirty-seventh check's program for packets, and what it keeps: how many bytes they had, the
 * number of the last one's network, and whether they are refused.
 */
	.balign	8
counter_program:
	.byte	0xbf, 0x16; .short 0; .long 0		/* r6 = r1, the packet */
	.byte	0x62, 0x0a; .short -4; .long 0		/* the key is 0, on the stack */
	.byte	0xbf, 0xa2; .short 0; .long 0		/* r2 = r10 */
	.byte	0x07, 0x02; .short 0; .long -4		/* r2 += -4 */
	.byte	0x18, 0x11; .short 0			/* r1 = the map */
counter_at:
	.long	0
	.quad	0
	.byte	0x85, 0x00; .short 0; .long 1		/* bpf_map_lookup_elem */
	.byte	0x55, 0x00; .short 1; .long 0		/* if r0 != 0, pass over one */
	.byte	0x95, 0x00; .short 0; .long 0		/* the end: no */
	.byte	0x61, 0x61; .short 0; .long 0		/* r1 = its length */
	.byte	0xdb, 0x10; .short 0; .long 0		/* add r1 to the first, atomically */
	.byte	0x61, 0x61; .short 40; .long 0		/* r1 = its network's number */
	.byte	0x7b, 0x10; .short 8; .long 0		/* the second = r1 */
	.byte	0x79, 0x00; .short 16; .long 0		/* r0 = the third */
	.byte	0x57, 0x00; .short 0; .long 1		/* r0 &= 1 */
	.byte	0xa7, 0x00; .short 0; .long 1		/* r0 ^= 1 */
	.byte	0x95, 0x00; .short 0; .long 0		/* the end */
counter_program_end:
counter_map:
	.long	2			/* BPF_MAP_TYPE_ARRAY */
	.long	4			/* key_size */
	.long	24			/* value_size */
	.long	1			/* max_entries */
	.long	0
counter_map_end:
counter_key:
	.long	0
	.balign	8
counter_load:
	.long	8					/* BPF_PROG_TYPE_CGROUP_SKB */
	.long	(counter_program_end - counter_program) / 8
	.quad	0, 0					/* the program, its license */
	.skip	24
counter_load_end:
counter_attach:
	.long	0, 0, 0, 0				/* the group, the program, which way */
connect_program:
	.byte	0xb7, 0x00; .short 0; .long 1		/* r0 = 1: it may */
	.byte	0x95, 0x00; .short 0; .long 0		/* the end */
connect_program_end:
	.balign	8
connect_load:
	.long	18					/* BPF_PROG_TYPE_CGROUP_SOCK_ADDR */
	.long	(connect_program_end - connect_program) / 8
	.quad	0, 0					/* the program, its license */
	.skip	44
	.long	10					/* BPF_CGROUP_INET4_CONNECT */
connect_load_end:
connect_attach:
	.long	0, 0, 10, 0				/* the group, the program, which way */
counter_value:
	.quad	0, 0, 0, 0				/* the map, the key, the value */
counted_packets:
	.quad	0, 0, 0

/* The thirty-third check: the event it asks for, what its function works with, and BPF's word. */
	.balign	8
probe_event:
	.long	0, EVENT_SIZE
	.skip	EVENT_SIZE - 8
probed_to:
	.quad	probed_inner
	.balign	16
probe_word:
	.long	PROBE_VALUE, 0, 0, 0
probe_text:
	.ascii	"probe"
probe_copy:
	.skip	5
	.balign	8
small_load:
	.long	0, 2			/* the kind, and two instructions */
	.quad	0, 0			/* the program, its license */
	.skip	24
small_load_end:
/* The forty-third check's event: a probe that takes a sample each time. */
	.balign	8
sample_event:
	.long	0, SAMPLE_EVENT_SIZE	/* the kind, as the probes' above, and the size */
	.quad	0			/* the start of a function, not its return */
	.quad	1			/* a sample each time */
	.quad	SAMPLE_REGS_AND_STACK
	.quad	0, 0			/* what a read gives, and no flags */
	.long	0, 0
	.quad	0, 0			/* the file and the place in it */
	.quad	0
	.quad	SAMPLED_REGISTERS
	.long	SAMPLE_STACK, 0

	.section .rodata
	.balign	8
probed_places:
	.quad	probed, at_1, at_2, at_3, at_4, at_5, at_6, at_7, at_8, at_9, at_10, at_11
	.quad	at_12, at_13, at_14, at_15, at_16, probed_fault
sysfs_name:
	.asciz	"sysfs"
sysfs_dir:
	.asciz	"/sys"
probe_kind_path:
	.asciz	"/sys/bus/event_source/devices/uprobe/type"
packet_license:
	.asciz	"Apache 2.0"
/* The twenty-fifth check: a timer that goes off once, in a millisecond, and what is told. */
	.balign	8
once_soon:
	.quad	0, 0, 0, 1000000
when_read:
	.long	1, 0x64, 0
/* The twenty-eighth check: a file the host gave, and what is said of it. */
first_path:
	.asciz	"/first.txt"
first_line:
	.ascii	"init: the host's first files are here\n"
first_line_end:
/* The twenty-seventh check: the guest's own network device, to be turned on, and two addresses. */
	.balign	8
loopback:
	.ascii	"lo"
	.skip	14
	.quad	1, 0, 0
at_four:
	.short	AF_INET
	.byte	0x1b, 0x58, 127, 0, 0, 1
	.quad	0
at_six:
	.short	AF_INET6
	.byte	0x1b, 0x59
	.long	0
	.skip	15
	.byte	1
	.long	0
/* The twenty-sixth check's disk, and the line of its long file that it reads. */
number_there:
	.ascii	"0027137\n"
disk_path:
	.asciz	"/disk"
image_dir:
	.asciz	"/image"
image_type:
	.asciz	"erofs"
image_options:
	.ascii	"dax=always"
image_options_end:
	.byte	0
mounts_path:
	.asciz	"/proc/mounts"
numbers_path:
	.asciz	"/image/numbers.txt"
image_program:
	.asciz	"/image/init"
/* What the host process is given for the eighteenth check. */
shared_name:
	.asciz	"shared"
shared_dir:
	.asciz	"/host"
twice_dir:
	.asciz	"/twice"
twice_path:
	.asciz	"/twice/mapped.txt"
shared_type:
	.asciz	"hosted"
shared_options:
	.asciz	"uid=1000,gid=1000"
word_path:
	.asciz	"/host/word.txt"
absent_path:
	.asciz	"/host/inner/word.txt"
made_path:
	.asciz	"/host/made.txt"
moved_path:
	.asciz	"/host/inner/moved.txt"
	.balign	8
spare_range:
	.quad	2 * PAGE, PAGE
misc_path:
	.asciz	"/proc/misc"
link_path:
	.asciz	"/to-host"
pressure_path:
	.asciz	"/proc/pressure/memory"
/* A trigger a program without privilege may set on any host: a window of whole seconds by two. */
pressure_trigger:
	.ascii	"some 150000 2000000"
pressure_trigger_end:
render_path:
	.asciz	"/dev/dri/renderD128"
render_subsystem:
	.asciz	"/sys/dev/char/226:128/device/subsystem"
sensors_path:
	.asciz	"/to-sensors"
peer_path:
	.asciz	"/host/peer.addr"
far_path:
	.asciz	"/host/far.addr"
ping_groups_path:
	.asciz	"/proc/sys/net/ipv4/ping_group_range"
ping_groups:
	.ascii	"0 2147483647\n"
ping_groups_end:
echo_request:
	.byte	8, 0			/* an echo request */
	.short	0, 0			/* its sum and its identifier, which the kernel makes */
	.byte	0, 1			/* its number */
	.ascii	"dsx ping"
called:
	.ascii	"calling\n"
called_line:
	.ascii	"init: somebody elsewhere connected to the guest\n"
called_line_end:
far_line:
	.ascii	"init: another computer answered\n"
far_line_end:
	.balign	4
probe_one:
	.long	1
spare_path:
	.asciz	"/spare"
meta_path:
	.asciz	"/meta"
meta_root:
	.asciz	"/meta_root"
ext4_name:
	.asciz	"ext4"
data_root:
	.asciz	"/data"
data_name:
	.asciz	"hosted_data"
data_options:
	.asciz	"contents=shared/contents"
data_folder:
	.asciz	"/data/the-thirty-ninth-checks-folder"
kept_path:
	.asciz	"/data/the-thirty-ninth-checks-folder/kept"
big_path:
	.asciz	"/data/the-thirty-ninth-checks-folder/big"
gone_data_path:
	.asciz	"/data/the-thirty-ninth-checks-folder/gone"
contents_dir:
	.asciz	"/host/contents/"
hex_digits:
	.ascii	"0123456789abcdef"
plain:
	.ascii	"DSXPLAIN"
synced_line:
	.ascii	"init: a file of /data was written and synced\n"
synced_line_end:
survived_line:
	.ascii	"init: what /data synced was there after the kernel ended\n"
survived_line_end:
kept_none_line:
	.ascii	"init: /data read 8 MiB and the kernel kept none of it\n"
kept_none_line_end:
data_free_text:
	.ascii	"init: /data free memory before the read 0x"
data_free_text_end:
data_free_then:
	.ascii	", after 0x"
data_free_then_end:
data_free_limit:
	.ascii	" bytes; it may be 0x200000 less\n"
data_free_limit_end:
cipher_line:
	.ascii	"init: /data's host files hold only cipher text\n"
cipher_line_end:
reused_line:
	.ascii	"init: a file of /data that was removed left its host file for the next\n"
reused_line_end:
ahead_line:
	.ascii	"init: a mapped file of /data was read from the host many pages at a time\n"
ahead_line_end:
mountstats_path:
	.asciz	"/proc/self/mountstats"
check_failure:
	.ascii	"init: check "
check_failure_end:
check_status:
	.ascii	" failed with status "
check_status_end:
went_round:
	.ascii	"init: check 6: the token went round in "
went_round_end:
went_round_ns:
	.ascii	" ns, "
went_round_ns_end:
went_round_counts:
	.ascii	" time stamp counts\n"
went_round_counts_end:
turn_thread:
	.ascii	"init: thread "
turn_thread_end:
turn_processor:
	.ascii	" ended on processor "
turn_processor_end:
turn_turns:
	.ascii	": "
turn_turns_end:
turn_longest:
	.ascii	" turns, the longest wait for one "
turn_longest_end:
turn_ns:
	.ascii	" ns, "
turn_ns_end:
turn_own:
	.ascii	" us on a processor in its own code, "
turn_own_end:
turn_kernel:
	.ascii	" us in the kernel, "
turn_kernel_end:
turn_asked:
	.ascii	" switches it asked for, "
turn_asked_end:
turn_forced:
	.ascii	" it did not\n"
turn_forced_end:
stat_path:
	.asciz	"/proc/stat"
data_failure:
	.ascii	"init: /data failed at line 0x"
data_failure_end:
data_returned:
	.ascii	" of init.S, the call there returning minus 0x"
data_returned_end:
reads_word:
	.ascii	"fstype hosted_data reads "
reads_word_end:
spare_file:
	.asciz	"/host/spare.img"
spare_word:
	.ascii	"init: a word for the disk"
spare_word_end:
large_line:
	.ascii	"init: large writes to a disk are where they belong in the host's file\n"
large_line_end:
mapped_path:
	.asciz	"/host/mapped.txt"
long_path:
	.asciz	"/host/long"
lost_path:
	.asciz	"/host/lost/page.bin"
lose_path:
	.asciz	"/host/lost/lose"
gone_path:
	.asciz	"/host/lost/gone"
pagemap_path:
	.ascii	"/proc/self/"
pagemap_name:
	.asciz	"pagemap"
	.balign	8
no_action:
	.quad	0, 0, 0, 0
lost_line:
	.ascii	"init: the pages of a lost file are told as lost\n"
lost_line_end:
box_path:
	.asciz	"/host/box"
word:
	.ascii	"from the host\n"
word_end:
word_name:
	.ascii	"word.txt"
word_name_end:
inner_name:
	.ascii	"inner"
inner_name_end:
line:
	.ascii	"init: a guest program runs\n"
line_end:
btf_path:
	.asciz	"/sys/kernel/btf/vmlinux"
zero_path:
	.asciz	"/dev/zero"
proc_prefix:
	.ascii	"/proc/"
proc_prefix_end:
syscall_suffix:
	.asciz	"/syscall"
syscall_suffix_end:
futex_number:
	.ascii	"202 "
futex_number_end:
futex_rest:
	.ascii	" 0x80 0x0 0x0 0x0 0x0 "
futex_rest_end:
digits:
	.ascii	"0123456789abcdef"
	.balign	8
two_milliseconds:
	.quad	0, 2000000
fifo_priority:
	.long	1
letter:
	.ascii	"x"
	.balign	8
/* Where the twenty-second check maps a page: the first beyond 39 bits is the second. */
	.balign	8
far_places:
	.quad	0x10000, 0x8000000000, 0x555555555000, 0x7fff00000000, 0

/* An itimerval: no interval, and 20 ms until it fires. */
soon:
	.quad	0, 0, 0, 20000
/* A timespec far longer than the test may take. */
long_sleep:
	.quad	60, 0
short_sleep:
	.quad	0, 20000000
/* The fifty-third check's sleep. */
millisecond:
	.quad	0, 1000000
proc_name:
	.asciz	"proc"
proc_dir:
	.asciz	"/proc"
cpuinfo_path:
	.asciz	"/proc/cpuinfo"
processor_line:
	.ascii	"processor\t: "
processor_line_end:
/* The line the eighth check is typed. */
expected:
	.ascii	"dsx\n"
expected_end:
devpts_name:
	.asciz	"devpts"
pts_dir:
	.asciz	"/dev/pts"
/* The master end opens through /dev/pts/ptmx, which this lets anyone open. */
devpts_options:
	.asciz	"ptmxmode=0666"
ptmx_path:
	.asciz	"/dev/pts/ptmx"
pts0_path:
	.asciz	"/dev/pts/0"
/* The line the ninth check writes through a pseudo terminal. */
pty_line:
	.ascii	"pty\n"
pty_line_end:
stack_path:
	.asciz	"/proc/self/stack"
stack_entry:
	.ascii	"[<0>]"
stack_entry_end:
tracefs_name:
	.asciz	"tracefs"
tracing_dir:
	.asciz	"/tracing"
event_path:
	.asciz	"/tracing/events/sched/sched_switch/enable"
event_on:
	.ascii	"1"
event_off:
	.ascii	"0"
trace_path:
	.asciz	"/tracing/trace"
event_name:
	.ascii	"sched_switch: "
event_name_end:
	.balign	4
/* 0: the other end of a pseudo terminal is unlocked. */
unlocked:
	.long	0
round_down:
	.long	ROUND_DOWN

own_path:
	.asciz	"/init"
again:
	.byte	AGAIN, 0
tell_places:
	.byte	PLACES, 0
random_path:
	.asciz	"/proc/sys/vm/mmap_rnd_bits"
most_random:
	.ascii	"32"
	.balign	8
one_processor:
	.quad	1

	.data
	.balign	8
/*
 * struct fscrypt_add_key_arg: a key named by its identifier, 64 bytes of it. Written: the
 * kernel puts the identifier in it, which the policy takes.
 */
add_key:
	.long	2, 0
	.skip	32
	.long	64, 0
	.skip	32
	.ascii	"the key of the thirty-ninth check, the same in each run it makes"
/* struct fscrypt_policy_v2: AES-256-XTS and AES-256-CTS, the identifier filled in. */
policy:
	.byte	2, 1, 4, 0, 0, 0, 0, 0
	.skip	16
	.balign	8
/* Two iovecs: the twenty-first check copies from the lost file to text. */
lost_to:
	.quad	0, 8
lost_from:
	.quad	0, 8
nobody:
	.long	0
call_cost:
	.ascii	"init: a system call took            "
call_digits_end:
	.ascii	" ns\n"
call_cost_end:
page_cost:
	.ascii	"init: a page mapped, written and taken away took            "
page_digits_end:
	.ascii	" ns\n"
page_cost_end:
fork_cost:
	.ascii	"init: a process made, ended and waited for took            "
fork_digits_end:
	.ascii	" ns\n"
fork_cost_end:
exec_cost:
	.ascii	"init: the same with a program run in it took            "
exec_digits_end:
	.ascii	" ns\n"
exec_cost_end:
/* The forty-sixth check: the switch of the folios of 64 KiB, and what it says. */
mthp_path:
	.asciz	"/sys/kernel/mm/transparent_hugepage/hugepages-64kB/enabled"
mthp_always:
	.ascii	"always"
mthp_always_end:
mthp_never:
	.ascii	"never"
mthp_never_end:
anon_path:
	.asciz	"/proc/hosted_anon"
app_said:
	.ascii	"init: an app's 32 MiB, half of it written, took without large folios "
app_said_end:
app_with:
	.ascii	"; with folios of 64 KiB "
app_with_end:
whose_own:
	.ascii	" KiB of its own memory, "
whose_own_end:
whose_fresh:
	.ascii	" KiB of zeros it did not write yet, "
whose_fresh_end:
whose_kernel:
	.ascii	" KiB of the kernel's"
whose_kernel_end:
vfork_cost:
	.ascii	"init: the same from a child made by vfork took            "
vfork_digits_end:
	.ascii	" ns\n"
vfork_cost_end:
heir_cost:
	.ascii	"init: a page of its maker's that a process read took            "
heir_digits_end:
	.ascii	" ns\n"
heir_cost_end:
look_cost:
	.ascii	"init: a look at a file of the host took            "
look_digits_end:
	.ascii	" ns\n"
look_cost_end:
read_cost:
	.ascii	"init: a file of the host opened, read and closed took            "
read_digits_end:
	.ascii	" ns\n"
read_cost_end:
made_cost:
	.ascii	"init: a file of the host made, written and removed took            "
made_digits_end:
	.ascii	" ns\n"
made_cost_end:
piece_cost:
	.ascii	"init: 64 KiB of a file of the host mapped and written took            "
piece_digits_end:
	.ascii	" ns\n"
piece_cost_end:
disk_cost:
	.ascii	"init: a page of a file on a disk that a program read took            "
disk_digits_end:
	.ascii	" ns\n"
disk_cost_end:
ran_cost:
	.ascii	"init: a process with a program from a disk run in it took            "
ran_digits_end:
	.ascii	" ns\n"
ran_cost_end:
link_again:
	.ascii	"again!!!"		/* what has the program start again */
link_back:
	.ascii	"init: a program of the host that started again was waited for and reached\n"
link_back_end:
link_cost:
	.ascii	"init: a word to a program of the host and back took            "
link_digits_end:
	.ascii	" ns\n"
link_cost_end:
outside_cost:
	.ascii	"init: a word over the network and back took            "
outside_digits_end:
	.ascii	" ns\n"
outside_cost_end:
datagram_cost:
	.ascii	"init: a datagram over the network and back took            "
datagram_digits_end:
	.ascii	" ns\n"
datagram_cost_end:
sleep_cost:
	.ascii	"init: a sleep of a millisecond took            "
sleep_digits_end:
	.ascii	" ns\n"
sleep_cost_end:
names_line:
	.ascii	"init: another computer answered a datagram\n"
names_line_end:
networks_line:
	.ascii	"init: the guest knows the host's addresses\n"
networks_line_end:
links_line:
	.ascii	"init: the host's networks are links of the guest's, and folders in /sys/class/net\n"
links_line_end:
class_net_path:
	.ascii	"/sys/class/net/"
class_net_path_end:
ifindex_name:
	.asciz	"/ifindex"
ifindex_name_end:
group_line:
	.ascii	"init: what was sent to a group came to its member\n"
group_line_end:
ended_line:
	.ascii	"init: a connection ended when another program ended it\n"
ended_line_end:
datagrams_ended_line:
	.ascii	"init: datagrams through the host ended when another program ended them\n"
datagrams_ended_line_end:
echoed_line:
	.ascii	"init: the host answered an echo request of ICMP\n"
echoed_line_end:
rules_line:
	.ascii	"init: a rule of the guest's own forbids a way, and its last rule leaves the host's\n"
rules_line_end:
vpn_line:
	.ascii	"init: a VPN app's device carried the app's packets, and its protected socket went to the host\n"
vpn_line_end:
asked_line:
	.ascii	"init: the host's resolver answered a name\n"
asked_line_end:
proxy_line:
	.ascii	"init: the host's proxy answered for the way\n"
proxy_line_end:
proxy_request:
	.ascii	"CONNECT 127.0.0.1:9 HTTP/1.1\r\nHost: 127.0.0.1:9\r\n\r\n"
proxy_request_end:
proxy_refused:
	.ascii	"HTTP/1.1 403 "
proxy_refused_end:
packets_line:
	.ascii	"init: what goes through the host is counted, and kept back\n"
packets_line_end:
group_dir:
	.asciz	"/group"
group_type:
	.asciz	"cgroup2"
routes_line:
	.ascii	"init: the guest's own routes come before the host\n"
routes_line_end:
	.balign	4
/* struct sockaddr_in, and from its address on struct ip_mreq: 239.255.77.77, on any network. */
group:
	.short	AF_INET, 0
	.byte	239, 255, 77, 77
	.quad	0
/* RTM_GETADDR for all there are, of every kind. */
which_addresses:
	.long	24
	.short	22, 0x301
	.long	1, 0, 0, 0
/* RTM_GETADDR for IPv4's alone, and RTM_GETLINK for all links. */
which_v4:
	.long	24
	.short	22, 0x301
	.long	1, 0
	.byte	AF_INET, 0, 0, 0
	.long	0
which_links:
	.long	32
	.short	18, 0x301
	.long	1, 0
	.long	0, 0, 0, 0
/* All TCP connections of IPv4 that are established. */
connections:
	.long	72
	.short	SOCK_DIAG_BY_FAMILY, 0x301
	.long	1, 0
	.byte	AF_INET, 6, 0, 0
	.long	1 << 1
	.skip	48
/* All UDP sockets of IPv4 that are connected. */
datagram_connections:
	.long	72
	.short	SOCK_DIAG_BY_FAMILY, 0x301
	.long	1, 0
	.byte	AF_INET, 17, 0, 0
	.long	1 << 1
	.skip	48
/*
 * RTM_NEWRULE, with an answer, as netd has them: the programs of user 0 reach nothing, and nothing
 * reaches what no rule before it took. RTM_DELRULE takes each away again.
 */
rule_closed:
	.long	rule_closed_end - rule_closed
	.short	RTM_NEWRULE, 0x605
	.long	1, 0
	.byte	AF_INET, 0, 0, 0, 0, 0, 0, FR_ACT_UNREACHABLE
	.long	0
	.short	8, FRA_PRIORITY
	.long	100
	.short	12, FRA_UID_RANGE
	.long	0, 0
rule_closed_end:
rule_closed6:
	.long	rule_closed6_end - rule_closed6
	.short	RTM_NEWRULE, 0x605
	.long	1, 0
	.byte	AF_INET6, 0, 0, 0, 0, 0, 0, FR_ACT_UNREACHABLE
	.long	0
	.short	8, FRA_PRIORITY
	.long	100
	.short	12, FRA_UID_RANGE
	.long	0, 0
rule_closed6_end:
rule_last:
	.long	rule_last_end - rule_last
	.short	RTM_NEWRULE, 0x605
	.long	1, 0
	.byte	AF_INET, 0, 0, 0, 0, 0, 0, FR_ACT_UNREACHABLE
	.long	0
	.short	8, FRA_PRIORITY
	.long	200
rule_last_end:
/* A program's VPN: its device, at first and when it is gone, and what it is told to be. */
tun_path:
	.asciz	"/tun"
	.balign	8
tun_file:
	.quad	0
tun_device:
	.asciz	"tun0"
	.skip	11
	.short	IFF_TUN | IFF_NO_PI
	.skip	22
tun_address:
	.asciz	"tun0"
	.skip	11
	.short	AF_INET, 0
	.byte	10, 9, 0, 1
	.skip	16
tun_up:
	.asciz	"tun0"
	.skip	11
	.short	1			/* IFF_UP */
	.skip	22
/* The way to the address that `elsewhere` names, through the device, in a table of its own. */
tun_route:
	.long	tun_route_end - tun_route
	.short	RTM_NEWROUTE, 0x405
	.long	1, 0
	.byte	AF_INET, 32, 0, 0, VPN_TABLE, 4, 253, 1	/* on the device, RTN_UNICAST */
	.long	0
	.short	8, 1			/* RTA_DST */
	.byte	192, 0, 2, 7
	.short	8, 4			/* RTA_OIF */
tun_route_device:
	.long	0
	.short	8, 7			/* RTA_PREFSRC */
	.byte	10, 9, 0, 1
tun_route_end:
/* What is not marked as protected looks in that table first, as Android's rule for a VPN has it. */
tun_rule:
	.long	tun_rule_end - tun_rule
	.short	RTM_NEWRULE, 0x605
	.long	1, 0
	.byte	AF_INET, 0, 0, 0, VPN_TABLE, 0, 0, FR_ACT_TO_TBL
	.long	FIB_RULE_INVERT
	.short	8, FRA_PRIORITY
	.long	100
	.short	8, FRA_FWMARK
	.long	PROTECTED
	.short	8, FRA_FWMASK
	.long	PROTECTED
tun_rule_end:
tun_rule_last:
	.long	tun_rule_last_end - tun_rule_last
	.short	RTM_NEWRULE, 0x605
	.long	1, 0
	.byte	AF_INET, 0, 0, 0, 0, 0, 0, FR_ACT_UNREACHABLE
	.long	0
	.short	8, FRA_PRIORITY
	.long	200
tun_rule_last_end:
protected_mark:
	.long	PROTECTED
	.balign	8
tun_packet:
	.skip	64
ping_to:
	.short	AF_INET, 0
	.long	0
	.quad	0
/* Addresses kept for documents, which no route of the guest's own leads to: port 9 of each. */
elsewhere:
	.short	AF_INET, 0x0900
	.byte	192, 0, 2, 7
	.quad	0
elsewhere6:
	.short	AF_INET6, 0x0900
	.long	0
	.byte	0x3f, 0xff, 0, 0
	.quad	0
	.byte	0, 0, 0, 7
	.long	0
/*
 * RTM_NEWROUTE, with an answer, into the main table. Each is for a block that no network has: it is
 * kept for documents.
 */
route_closed:
	.long	route_closed_end - route_closed
	.short	RTM_NEWROUTE, 0x405
	.long	1, 0
	.byte	AF_INET, 24, 0, 0, 254, 4, 0, 7	/* RTN_UNREACHABLE */
	.long	0
	.short	8, 1			/* RTA_DST */
	.byte	198, 51, 100, 0
route_closed_end:
route_open:
	.long	route_open_end - route_open
	.short	RTM_NEWROUTE, 0x405
	.long	1, 0
	.byte	AF_INET, 24, 0, 0, 254, 4, 253, 1	/* on the device, RTN_UNICAST */
	.long	0
	.short	8, 1			/* RTA_DST */
	.byte	203, 0, 113, 0
	.short	8, 4			/* RTA_OIF */
	.long	1
	.short	8, 7			/* RTA_PREFSRC */
	.byte	127, 0, 0, 1
route_open_end:
route_closed6:
	.long	route_closed6_end - route_closed6
	.short	RTM_NEWROUTE, 0x405
	.long	1, 0
	.byte	AF_INET6, 32, 0, 0, 254, 4, 0, 7
	.long	0
	.short	20, 1			/* RTA_DST */
	.byte	0x20, 0x01, 0x0d, 0xb8
	.quad	0
	.long	0
route_closed6_end:
/* struct sockaddr_in and sockaddr_in6: an address each of them is for, and the port 9. */
closed:
	.short	AF_INET, 0x0900
	.byte	198, 51, 100, 7
	.quad	0
open:
	.short	AF_INET, 0x0900
	.byte	203, 0, 113, 7
	.quad	0
closed6:
	.short	AF_INET6, 0x0900
	.long	0
	.byte	0x20, 0x01, 0x0d, 0xb8
	.quad	0
	.byte	0, 0, 0, 7
	.long	0
/* The names at the top, as the protocol for names asks for them. */
/* A client's word of NTP, which is zeros but for what it is. */
what_time:
	.byte	0x1b
	.zero	47
	.set	WHAT_TIME, . - what_time
/* The address of `localhost`, asked for in DNS: behind its length as for a stream. */
question_length:
	.byte	0, question_end - question
question:
	.byte	0x5a, 0x5b, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0
	.byte	9
	.ascii	"localhost"
	.byte	0, 0, 1, 0, 1
question_end:
/* Where the host's proxy is in the guest itself: 127.0.0.1, port 3128. */
proxy_here:
	.short	AF_INET, 0x380c
	.byte	127, 0, 0, 1
	.quad	0
/* A name server on another computer. Connecting a datagram socket to it sends nothing. */
far_names:
	.short	AF_INET, 0x3500
	.byte	1, 1, 1, 1
	.quad	0
/* Where names are asked for in the guest itself: 127.0.0.1, port 53. */
names_here:
	.short	AF_INET, 0x3500
	.byte	127, 0, 0, 1
	.quad	0
step_line:
	.ascii	"init: outside, this step failed: "
step_failed:
	.ascii	"?, "
error_failed:
	.ascii	"00\n"
step_line_end:
	.balign	4
/* The connection, to be read and to be written. */
link_wait:
	.long	0
	.short	1 | 4, 0
	.balign	8
own_arguments:
	.quad	0, 0, 0

	.balign	8
/*
 * What /proc/self/pagemap is asked: its size and flags; from where, to where, and how far it
 * came; where the answer goes and its room; the most pages; and which kind of page.
 */
scan:
	.quad	96, SCAN_AND_PROTECT, 0, 0, 0, 0, 4, 0, 0, IS_WRITTEN, 0, IS_WRITTEN
	.bss
	.balign	8
/* The check that runs now, from the fortieth on, for what check_failed says. */
check_now:
	.skip	4
/* The fiftieth check: what /proc/pressure/memory says. */
pressure_room:
	.skip	256
	.balign	8
/* The fifty-first check: the render node's struct drm_version, asked with no room for names. */
render_version:
	.skip	64
	.balign	8
/* The forty-seventh check: the word the child writes, and a word its debugger reads. */
watch_word:
	.skip	8
peeked:
	.skip	8
/* The forty-sixth check: /proc/hosted_anon before the app, and what the app added each time. */
anon_before:
	.skip	ANON_SIZE
anon_never:
	.skip	ANON_SIZE
anon_mthp:
	.skip	ANON_SIZE
/* Where a fault was, and where the program goes on after it. */
fault_was_at:
	.skip	8
fault_goes_on:
	.skip	8
count_read:
	.skip	8
probe_files:
	.skip	PROBES * 4
return_file:
	.skip	4
refused_file:
	.skip	4
says_no:
	.skip	4
	.balign	8
places:
	.skip	16
first_places:
	.skip	16
places_pipe:
	.skip	8
about_file:
	.skip	STAT_ROOM
data_fd:
	.skip	8
host_path:
	.skip	64
hex_room:
	.skip	16
data_step:
	.skip	8
data_free_before:
	.skip	8
data_free_after:
	.skip	8
failure_room:
	.skip	128
usage:
	.skip	USAGE_SIZE
seen:
	.long	0
	.balign	8
action:
	.skip	32
stack:
	.skip	24
/* The two ends of the pipe, to read and to write, and the byte read from it. */
pipe:
	.skip	8
byte:
	.skip	1
	.balign	16
alternate:
	.skip	ALTERNATE_SIZE
/* The processors the program may run on, and the threads of the sixth check. */
cpus:
	.skip	8
threads:
	.skip	8
/* Two timespecs: when the token set out, and when it came back for the last time. */
began:
	.skip	16
ended:
	.skip	16
/* The time stamp counts at those two moments. */
began_count:
	.skip	8
ended_count:
	.skip	8
/* What each thread kept of its turns, its id while it runs, and a line of what the failure says. */
turn_records:
	.skip	MOST_THREADS * RECORD
turn_ids:
	.skip	MOST_THREADS * 4
turn_room:
	.skip	256
	.balign	64
token:
	.skip	64
	.balign	16
stacks:
	.skip	MOST_THREADS * THREAD_STACK
/* What the seventh check read, and the name cpuid gives with a zero after it. */
text:
	.skip	TEXT_SIZE
/* The thirty-seventh check: the two addresses it is given, and others. */
peer:
	.skip	48
address:
	.skip	32
mapped:
	.skip	32
address_length:
	.skip	4
hosts_address:
	.skip	4
/* struct ifreq */
network:
	.skip	40
/* The path of a file in a network's folder in /sys/class/net. */
class_net_file:
	.skip	48
called_at:
	.skip	8
	.balign	8
brand:
	.skip	52
/* The line the eighth check read, and then the ninth. */
typed:
	.skip	16
/* The number of the ninth check's pseudo terminal. */
pty_number:
	.skip	4
	.balign	4
/*
 * The eleventh check: its pipe's two ends, the word the two processes each change, the
 * child's status, and the control word the child finds.
 */
family:
	.skip	8
own:
	.skip	4
child_status:
	.skip	4
control:
	.skip	4
/* The twelfth check: the child's registers and its floating point state as it read them. */
	.balign	16
seen_regs:
	.skip	27 * 8
	.balign	16
seen_fp:
	.skip	512
/* The tenth check: the word its first thread sleeps on, the sum, and the threads' ids. */
gate:
	.skip	4
sum:
	.skip	4
ids:
	.skip	MOST_THREADS * 4
/* The thirty-sixth check: what a userfaultfd is asked, and the parts that were written. */
	.balign	8
asked:
	.skip	5 * 8
regions:
	.skip	4 * 3 * 8
	.balign	16
adder_stacks:
	.skip	MOST_THREADS * THREAD_STACK
/* The fortieth to forty-second checks. */
	.balign	8
first_cpu:
	.skip	8
second_cpu:
	.skip	8
woke_at:
	.skip	16
barrier_done:
	.skip	4
sleeper_ready:
	.skip	4
woke:
	.skip	4
vforked:
	.skip	4
waiter_word:
	.skip	4
waiter_done:
	.skip	4
	.balign	16
pieces:
	.skip	FILL_PIECES * 16
expected_line:
	.skip	256
syscall_path:
	.skip	64
