// Reads the plaintext of OpenSSL connections as it passes through SSL_write and SSL_read, and
// the addresses of the connection it belongs to, for the agent to follow like any other stream.
//
// Written without kernel headers so it builds anywhere clang does: the few kernel structures it
// touches (the register set and the start of `struct sock`) have layouts that don't change.
// Build with `clang -O2 -g -target bpf -DARCH_X86_64` (or `-DARCH_ARM64`).

typedef unsigned char u8;
typedef unsigned short u16;
typedef unsigned int u32;
typedef unsigned long long u64;

#define SEC(name) __attribute__((section(name), used))
#define __uint(name, val) int(*name)[val]
#define __type(name, val) __typeof__(val) *name

#define BPF_MAP_TYPE_HASH 1
#define BPF_MAP_TYPE_RINGBUF 27
#define BPF_ANY 0

static void *(*bpf_map_lookup_elem)(void *map, const void *key) = (void *)1;
static long (*bpf_map_update_elem)(void *map, const void *key, const void *value, u64 flags) = (void *)2;
static long (*bpf_map_delete_elem)(void *map, const void *key) = (void *)3;
static u64 (*bpf_get_current_pid_tgid)(void) = (void *)14;
static long (*bpf_probe_read_user)(void *dst, u32 size, const void *src) = (void *)112;
static long (*bpf_probe_read_kernel)(void *dst, u32 size, const void *src) = (void *)113;
static void *(*bpf_ringbuf_reserve)(void *ringbuf, u64 size, u64 flags) = (void *)131;
static void (*bpf_ringbuf_submit)(void *data, u64 flags) = (void *)132;

#if defined(ARCH_X86_64)
struct pt_regs {
    unsigned long r15, r14, r13, r12, bp, bx, r11, r10, r9, r8, ax, cx, dx, si, di, orig_ax, ip, cs, flags, sp, ss;
};
#define ARG1(c) ((c)->di)
#define ARG2(c) ((c)->si)
#define ARG3(c) ((c)->dx)
#define ARG4(c) ((c)->cx)
#define RET(c) ((c)->ax)
#elif defined(ARCH_ARM64)
struct pt_regs {
    u64 regs[31];
    u64 sp, pc, pstate;
};
#define ARG1(c) ((c)->regs[0])
#define ARG2(c) ((c)->regs[1])
#define ARG3(c) ((c)->regs[2])
#define ARG4(c) ((c)->regs[3])
#define RET(c) ((c)->regs[0])
#else
#error "set -DARCH_X86_64 or -DARCH_ARM64"
#endif

// Plaintext is sent in pieces of this size, up to PIECES per call; the rest is reported as lost.
#define PIECE 4096
#define PIECES 4

#define DIR_WRITE 0
#define DIR_READ 1
#define DIR_CLOSE 2

struct piece {
    u32 pid;
    u32 dir;
    u32 saddr; // the local end, in network order
    u32 daddr; // the remote end
    u16 sport; // host order
    u16 dport; // host order
    u32 len;   // bytes in data
    u32 lost;  // bytes of this call that didn't fit and were dropped
    u8 data[PIECE];
};

struct call {
    u64 ssl;
    u64 buf;
    u64 count_ptr; // the `_ex` calls report their length through a pointer
};

struct conn_key {
    u32 pid;
    u32 pad;
    u64 ssl;
};

struct conn {
    u32 saddr;
    u32 daddr;
    u16 sport;
    u16 dport;
};

struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, 8192);
    __type(key, u64);
    __type(value, struct call);
} calls SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, 65536);
    __type(key, struct conn_key);
    __type(value, struct conn);
} conns SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_RINGBUF);
    __uint(max_entries, 4 * 1024 * 1024);
} events SEC(".maps");

// Remembers the arguments of a call into OpenSSL, until it returns.
static __attribute__((always_inline)) int enter(struct pt_regs *ctx, int ex) {
    u64 id = bpf_get_current_pid_tgid();
    struct call c = {};
    c.ssl = ARG1(ctx);
    c.buf = ARG2(ctx);
    c.count_ptr = ex ? ARG4(ctx) : 0;
    bpf_map_update_elem(&calls, &id, &c, BPF_ANY);
    return 0;
}

static __attribute__((always_inline)) int leave(struct pt_regs *ctx, int ex, u32 dir) {
    u64 id = bpf_get_current_pid_tgid();
    struct call *c = bpf_map_lookup_elem(&calls, &id);
    if (!c)
        return 0;
    struct call call = *c;
    bpf_map_delete_elem(&calls, &id);

    long ret = (int)RET(ctx);
    u64 total = 0;
    if (ex) {
        // `_ex` returns 1 for success and puts the byte count where the last argument points.
        if (ret != 1 || !call.count_ptr || bpf_probe_read_user(&total, sizeof(total), (void *)call.count_ptr))
            return 0;
    } else if (ret > 0) {
        total = ret;
    }
    if (total == 0)
        return 0;

    struct conn_key key = {};
    key.pid = id >> 32;
    key.ssl = call.ssl;
    struct conn *conn = bpf_map_lookup_elem(&conns, &key);
    if (!conn)
        return 0;

#pragma unroll
    for (int i = 0; i < PIECES; i++) {
        u64 done = (u64)i * PIECE;
        if (done >= total)
            break;
        struct piece *p = bpf_ringbuf_reserve(&events, sizeof(*p), 0);
        if (!p)
            return 0;
        u64 left = total - done;
        u32 n = left > PIECE ? PIECE : (u32)left;
        p->pid = key.pid;
        p->dir = dir;
        p->saddr = conn->saddr;
        p->daddr = conn->daddr;
        p->sport = conn->sport;
        p->dport = conn->dport;
        p->len = n;
        // Whatever the last piece can't carry is counted, so the reader can keep its place.
        p->lost = (i == PIECES - 1 && left > PIECE) ? (u32)(left - PIECE) : 0;
        if (bpf_probe_read_user(p->data, n, (void *)(call.buf + done))) {
            p->len = 0;
        }
        bpf_ringbuf_submit(p, 0);
    }
    return 0;
}

SEC("uprobe")
int ssl_write_enter(struct pt_regs *ctx) { return enter(ctx, 0); }
SEC("uretprobe")
int ssl_write_leave(struct pt_regs *ctx) { return leave(ctx, 0, DIR_WRITE); }
SEC("uprobe")
int ssl_write_ex_enter(struct pt_regs *ctx) { return enter(ctx, 1); }
SEC("uretprobe")
int ssl_write_ex_leave(struct pt_regs *ctx) { return leave(ctx, 1, DIR_WRITE); }
SEC("uprobe")
int ssl_read_enter(struct pt_regs *ctx) { return enter(ctx, 0); }
SEC("uretprobe")
int ssl_read_leave(struct pt_regs *ctx) { return leave(ctx, 0, DIR_READ); }
SEC("uprobe")
int ssl_read_ex_enter(struct pt_regs *ctx) { return enter(ctx, 1); }
SEC("uretprobe")
int ssl_read_ex_leave(struct pt_regs *ctx) { return leave(ctx, 1, DIR_READ); }

// The end of a connection: told to the reader, and forgotten here.
SEC("uprobe")
int ssl_free(struct pt_regs *ctx) {
    struct conn_key key = {};
    key.pid = bpf_get_current_pid_tgid() >> 32;
    key.ssl = ARG1(ctx);
    struct conn *conn = bpf_map_lookup_elem(&conns, &key);
    if (!conn)
        return 0;
    struct piece *p = bpf_ringbuf_reserve(&events, sizeof(*p), 0);
    if (p) {
        p->pid = key.pid;
        p->dir = DIR_CLOSE;
        p->saddr = conn->saddr;
        p->daddr = conn->daddr;
        p->sport = conn->sport;
        p->dport = conn->dport;
        p->len = 0;
        p->lost = 0;
        bpf_ringbuf_submit(p, 0);
    }
    bpf_map_delete_elem(&conns, &key);
    return 0;
}

// The kernel's TCP send and receive paths run inside SSL_write and SSL_read, on the same thread,
// which is how a connection's SSL object learns its addresses. `struct sock` starts with
// `struct sock_common`: daddr (4), rcv_saddr (4), hash (4), dport (2, network order), num (2, the
// local port), family (2).
static __attribute__((always_inline)) int learn(struct pt_regs *ctx) {
    u64 id = bpf_get_current_pid_tgid();
    struct call *c = bpf_map_lookup_elem(&calls, &id);
    if (!c)
        return 0;
    const char *sk = (const char *)ARG1(ctx);
    u16 family = 0;
    bpf_probe_read_kernel(&family, sizeof(family), sk + 16);
    if (family != 2) // AF_INET
        return 0;
    struct conn conn = {};
    u16 dport = 0;
    bpf_probe_read_kernel(&conn.daddr, sizeof(conn.daddr), sk + 0);
    bpf_probe_read_kernel(&conn.saddr, sizeof(conn.saddr), sk + 4);
    bpf_probe_read_kernel(&dport, sizeof(dport), sk + 12);
    bpf_probe_read_kernel(&conn.sport, sizeof(conn.sport), sk + 14);
    conn.dport = (dport >> 8) | (dport << 8);
    struct conn_key key = {};
    key.pid = id >> 32;
    key.ssl = c->ssl;
    bpf_map_update_elem(&conns, &key, &conn, BPF_ANY);
    return 0;
}

SEC("kprobe/tcp_sendmsg")
int tcp_sendmsg_seen(struct pt_regs *ctx) { return learn(ctx); }
SEC("kprobe/tcp_recvmsg")
int tcp_recvmsg_seen(struct pt_regs *ctx) { return learn(ctx); }

char LICENSE[] SEC("license") = "GPL";
