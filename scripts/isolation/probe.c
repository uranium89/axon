/* Original synthetic CI fixture only. Never launch arbitrary agents here. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

static void require(bool ok, const char *description) {
    if (!ok) {
        fprintf(stderr, "FAIL: %s (errno=%d)\n", description, errno);
        exit(1);
    }
}

static void absent(const char *path, const char *description) {
    int fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    if (fd >= 0) {
        close(fd);
        require(false, description);
    }
    require(errno == ENOENT || errno == EACCES || errno == ENOTDIR, description);
}

static void readonly(const char *path) {
    int fd = open(path, O_WRONLY | O_CLOEXEC);
    if (fd >= 0) {
        close(fd);
        require(false, "unexpected writable fixture");
    }
    /* The fixture itself is mode 0666; the mount must enforce read-only. */
    require(errno == EROFS, "read-only mount");
}

static void different_namespace(const char *path, const char *host) {
    char name[128];
    ssize_t n = readlink(path, name, sizeof(name) - 1);
    require(n > 0 && (size_t)n < sizeof(name) - 1, "namespace identity");
    name[n] = '\0';
    require(strcmp(name, host) != 0, "namespace must differ from host");
}

static void no_caps(void) {
    FILE *f = fopen("/proc/self/status", "r");
    require(f != NULL, "proc status");
    char line[256];
    unsigned long long value = 1;
    bool seen = false;
    while (fgets(line, sizeof(line), f)) {
        if (sscanf(line, "CapEff: %llx", &value) == 1) {
            seen = true;
            break;
        }
    }
    fclose(f);
    require(seen && value == 0, "no effective capabilities");
}

static void network(const char *port) {
    struct ifaddrs *interfaces = NULL;
    require(getifaddrs(&interfaces) == 0, "enumerate network interfaces");
    bool loopback = false;
    bool outside = false;
    for (struct ifaddrs *item = interfaces; item; item = item->ifa_next) {
        if (item->ifa_flags & IFF_LOOPBACK) loopback = true;
        else outside = true;
    }
    freeifaddrs(interfaces);
    require(loopback && !outside, "only private loopback available");

    char *end = NULL;
    long number = strtol(port, &end, 10);
    require(end != port && *end == '\0' && number > 0 && number <= 65535,
            "valid synthetic loopback port");
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    require(fd >= 0, "test socket");
    struct sockaddr_in addr = {0};
    addr.sin_family = AF_INET;
    addr.sin_port = htons((unsigned short)number);
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int result = connect(fd, (struct sockaddr *)&addr, sizeof(addr));
    int error = errno;
    close(fd);
    require(result == -1 && (error == ECONNREFUSED || error == ENETUNREACH ||
                             error == EHOSTUNREACH),
            "host loopback listener not reachable");
}

int main(int argc, char **argv) {
    require(argc == 6, "fixture arguments");
    require(getuid() == 65532 && getgid() == 65532 &&
            geteuid() == 65532 && getegid() == 65532, "numeric nonroot identity");
    require(getpid() == 1, "private PID namespace");
    require(prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1, "no new privileges");
    no_caps();
    different_namespace("/proc/self/ns/pid", argv[2]);
    different_namespace("/proc/self/ns/net", argv[3]);
    different_namespace("/proc/self/ns/mnt", argv[4]);
    require(getenv("AXON_HOST_CANARY") == NULL, "host environment not inherited");
    require(getenv("HOME") && strcmp(getenv("HOME"), "/tmp") == 0,
            "synthetic home only");

    if (strcmp(argv[1], "teardown") == 0) {
        pid_t child = fork();
        require(child >= 0, "spawn synthetic descendant");
        if (child == 0) for (;;) pause();
        puts("READY");
        fflush(stdout);
        for (;;) pause();
    }

    bool session_mode = strncmp(argv[1], "session-", 8) == 0;
    bool factory_mode = strcmp(argv[1], "factory-normal") == 0 ||
                        strcmp(argv[1], "factory-hang") == 0 || session_mode;
    if (factory_mode) {
        require(prctl(PR_GET_SECCOMP, 0, 0, 0, 0) == 2, "seccomp active");
        absent("/workspace/input", "no workspace bind");
        absent("/var/run/docker.sock", "no daemon socket");
        absent("/run/docker.sock", "no daemon socket");
        readonly("/root-write-canary");
        int scratch = open("/tmp/factory-scratch", O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        require(scratch >= 0 && write(scratch, "ok", 2) == 2, "bounded scratch write");
        close(scratch);
        require(unlink("/tmp/factory-scratch") == 0, "scratch cleanup");
        network(argv[5]);
    }
    if (session_mode) {
        char line[8192];
        require(fgets(line, sizeof(line), stdin) != NULL
                && strstr(line, "\"method\":\"initialize\"") != NULL,
                "review worker initialize");
        puts("{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{},\"authMethods\":[]}}");
        fflush(stdout);
        require(fgets(line, sizeof(line), stdin) != NULL
                && strstr(line, "\"method\":\"session/new\"") != NULL,
                "review worker new session");
        if (strcmp(argv[1], "session-auth") == 0) {
            puts("{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32000,\"message\":\"synthetic auth required\"}}");
            fflush(stdout);
            require(fgets(line, sizeof(line), stdin) == NULL && feof(stdin),
                    "auth required never sends credential or prompt");
            return 0;
        }
        puts("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"sessionId\":\"synthetic\"}}");
        fflush(stdout);
        if (strcmp(argv[1], "session-refuse") == 0 || strcmp(argv[1], "session-stale") == 0 ||
            strcmp(argv[1], "session-digest") == 0) {
            require(fgets(line, sizeof(line), stdin) == NULL && feof(stdin),
                    "refused review must send no prompt");
            return 0;
        }
        require(fgets(line, sizeof(line), stdin) != NULL, "approved prompt required");
        static const char expected[] = "{\"id\":2,\"jsonrpc\":\"2.0\",\"method\":\"session/prompt\",\"params\":{\"prompt\":[{\"text\":\"{\\\"instruction\\\":\\\"Explain selected\\\",\\\"selectedContext\\\":[{\\\"endByte\\\":24,\\\"path\\\":\\\"fixture.txt\\\",\\\"revision\\\":0,\\\"sha256\\\":\\\"303dc943d35861fe8b4effaf7265e283ed5065eac535e40f10a258c86d37f13a\\\",\\\"startByte\\\":15,\\\"text\\\":\\\"界\\\\r\\\\n🦀\\\"}]}\",\"type\":\"text\"}],\"sessionId\":\"synthetic\"}}\n";
        require(strcmp(line, expected) == 0, "exact selected-only serialized prompt");
        if (strcmp(argv[1], "session-cancel") == 0) {
            pid_t child = fork();
            require(child >= 0, "spawn reviewed prompt descendant");
            if (child == 0) for (;;) pause();
            puts("{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"synthetic\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"partial\"}}}}");
            fflush(stdout);
            for (;;) pause();
        }
        int patch = strcmp(argv[1], "session-patch") == 0 || strcmp(argv[1], "session-patch-refuse") == 0;
        require(strcmp(argv[1], "session-normal") == 0 || patch, "known session case");
        puts("{\"jsonrpc\":\"2.0\",\"id\":\"peer-permission\",\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"synthetic\",\"toolCall\":{\"toolCallId\":\"a\",\"title\":\"write\"},\"options\":[{\"optionId\":\"any\",\"name\":\"Allow always\",\"kind\":\"allow_always\"}]}}");
        fflush(stdout);
        require(fgets(line, sizeof(line), stdin) != NULL &&
                strcmp(line, "{\"id\":\"peer-permission\",\"jsonrpc\":\"2.0\",\"result\":{\"outcome\":{\"outcome\":\"cancelled\"}}}\n") == 0,
                "permission always denied");
        if (patch) puts("{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"synthetic\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"{\\\"kind\\\":\\\"axon.patch.v1\\\",\\\"path\\\":\\\"fixture.txt\\\",\\\"revision\\\":0,\\\"edits\\\":[{\\\"startByte\\\":15,\\\"endByte\\\":18,\\\"replacement\\\":\\\"中\\\"}]}\"}}}}");
        else puts("{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"synthetic\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"chunk\\u001b界\"}}}}");
        puts("{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"stopReason\":\"end_turn\"}}");
        fflush(stdout);
        require(fgets(line, sizeof(line), stdin) == NULL && feof(stdin), "reviewed turn closes stdin");
        return 0;
    }
    if (strcmp(argv[1], "supervisor-hang") == 0 || strcmp(argv[1], "factory-hang") == 0) {
        char line[4096];
        require(fgets(line, sizeof(line), stdin) != NULL
                && strstr(line, "\"method\":\"initialize\"") != NULL,
                "blocked worker initialize request");
        pid_t child = fork();
        require(child >= 0, "spawn synthetic descendant");
        if (child == 0) for (;;) pause();
        fputs("READY\n", stderr);
        fflush(stderr);
        /* No ACP reply: the actual Rust worker blocks on stdout. */
        for (;;) pause();
    }
    if (strcmp(argv[1], "supervisor-normal") == 0 || strcmp(argv[1], "factory-normal") == 0) {
        char line[4096];
        require(fgets(line, sizeof(line), stdin) != NULL
                && strstr(line, "\"method\":\"initialize\"") != NULL,
                "initialize request");
        puts("{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{},\"authMethods\":[]}}");
        fflush(stdout);
        require(fgets(line, sizeof(line), stdin) != NULL
                && strstr(line, "\"method\":\"session/new\"") != NULL,
                "session request");
        puts("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"sessionId\":\"synthetic\"}}");
        fflush(stdout);
        require(fgets(line, sizeof(line), stdin) == NULL && feof(stdin),
                "stdin closed after handshake");
        return 0;
    }
    require(strcmp(argv[1], "check") == 0, "known fixture mode");

    int fd = open("/workspace/input", O_RDONLY | O_CLOEXEC);
    require(fd >= 0, "authorized workspace read");
    char input[32] = {0};
    require(read(fd, input, sizeof(input)) == 6 &&
            memcmp(input, "inside", 6) == 0, "exact synthetic workspace bytes");
    close(fd);
    readonly("/workspace/input");
    readonly("/root-write-canary");
    absent("/workspace/escape", "outside symlink not reachable");
    absent("/var/run/docker.sock", "no daemon socket");
    absent("/run/docker.sock", "no daemon socket");
    absent(argv[5], "host outside synthetic file not reachable");

    fd = open("/tmp/scratch", O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    require(fd >= 0 && write(fd, "ok", 2) == 2, "bounded temporary write");
    close(fd);
    require(unlink("/tmp/scratch") == 0, "temporary cleanup");
    const char *port = getenv("AXON_LOOPBACK_PORT");
    require(port != NULL, "synthetic local port");
    network(port);
    puts("PASS: nonroot, no capabilities/new privileges, namespace identity, "
         "read-only root/workspace, outside/environment denial, temporary write, "
         "network isolation");
    return 0;
}
