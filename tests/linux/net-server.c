/* H10.6: bind/listen/accept4 and loopback, exercised through real glibc. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <unistd.h>

#define TCP_PORT 45678
#define UDP_PORT 45679
#define TCP6_PORT 45680
#define UDP6_PORT 45681

static int fail(const char *what) {
    fprintf(stderr, "NET-SERVER-FAIL %s errno=%d\n", what, errno);
    return 1;
}

int main(void) {
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    if (listener < 0) return fail("socket-listener");
    int one = 1;
    setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);

    struct sockaddr_in addr;
    memset(&addr, 0, sizeof addr);
    addr.sin_family = AF_INET;
    addr.sin_port = htons(TCP_PORT);
    if (inet_pton(AF_INET, "127.0.0.1", &addr.sin_addr) != 1) return fail("inet-pton");
    if (bind(listener, (struct sockaddr *)&addr, sizeof addr) < 0) return fail("bind");
    if (listen(listener, 4) < 0) return fail("listen");

    int option = 0;
    socklen_t option_len = sizeof option;
    if (getsockopt(listener, SOL_SOCKET, SO_TYPE, &option, &option_len) < 0 ||
        option != SOCK_STREAM)
        return fail("getsockopt-type-tcp");
    option_len = sizeof option;
    if (getsockopt(listener, SOL_SOCKET, SO_ACCEPTCONN, &option, &option_len) < 0 || !option)
        return fail("getsockopt-acceptconn");

    errno = 0;
    int empty = accept4(listener, NULL, NULL, SOCK_NONBLOCK);
    if (empty >= 0 || errno != EAGAIN) return fail("accept4-empty");

    int duplicate = socket(AF_INET, SOCK_STREAM, 0);
    if (duplicate < 0) return fail("socket-duplicate");
    errno = 0;
    if (bind(duplicate, (struct sockaddr *)&addr, sizeof addr) >= 0 || errno != EADDRINUSE)
        return fail("bind-duplicate");
    close(duplicate);

    int refused = socket(AF_INET, SOCK_STREAM, 0);
    if (refused < 0) return fail("socket-refused");
    struct sockaddr_in closed_addr = addr;
    closed_addr.sin_port = htons(TCP_PORT + 1);
    errno = 0;
    if (connect(refused, (struct sockaddr *)&closed_addr, sizeof closed_addr) >= 0 ||
        errno != ECONNREFUSED)
        return fail("connect-refused");
    close(refused);

    struct sockaddr_in bound;
    socklen_t bound_len = sizeof bound;
    if (getsockname(listener, (struct sockaddr *)&bound, &bound_len) < 0)
        return fail("getsockname");
    if (bound.sin_family != AF_INET || ntohs(bound.sin_port) != TCP_PORT)
        return fail("getsockname-value");

    int client = socket(AF_INET, SOCK_STREAM, 0);
    if (client < 0) return fail("socket-client");
    if (connect(client, (struct sockaddr *)&addr, sizeof addr) < 0) return fail("connect");

    struct sockaddr_in peer;
    socklen_t peer_len = sizeof peer;
    int server = accept(listener, (struct sockaddr *)&peer, &peer_len);
    if (server < 0) return fail("accept");
    if (peer_len < sizeof peer || peer.sin_family != AF_INET ||
        ntohs(peer.sin_port) == 0 || peer.sin_addr.s_addr != htonl(0x7f000001))
        return fail("accept-address");

    char buffer[32];
    if (send(client, "ping", 4, 0) != 4) return fail("send-client");
    ssize_t n = recv(server, buffer, sizeof buffer, 0);
    if (n != 4 || memcmp(buffer, "ping", 4) != 0) return fail("recv-server");
    if (send(server, "pong", 4, 0) != 4) return fail("send-server");
    n = recv(client, buffer, sizeof buffer, 0);
    if (n != 4 || memcmp(buffer, "pong", 4) != 0) return fail("recv-client");

    struct iovec ping_iov[2] = {{(void *)"pi", 2}, {(void *)"ng", 2}};
    struct msghdr ping_msg;
    memset(&ping_msg, 0, sizeof ping_msg);
    ping_msg.msg_iov = ping_iov;
    ping_msg.msg_iovlen = 2;
    if (sendmsg(client, &ping_msg, 0) != 4) return fail("sendmsg-client");
    char part_a[2], part_b[2];
    struct iovec recv_iov[2] = {{part_a, 2}, {part_b, 2}};
    struct msghdr recv_msg;
    memset(&recv_msg, 0, sizeof recv_msg);
    recv_msg.msg_iov = recv_iov;
    recv_msg.msg_iovlen = 2;
    n = recvmsg(server, &recv_msg, 0);
    if (n != 4 || memcmp(part_a, "pi", 2) != 0 || memcmp(part_b, "ng", 2) != 0)
        return fail("recvmsg-server");

    struct iovec pong_iov[2] = {{(void *)"po", 2}, {(void *)"ng", 2}};
    struct msghdr pong_msg;
    memset(&pong_msg, 0, sizeof pong_msg);
    pong_msg.msg_iov = pong_iov;
    pong_msg.msg_iovlen = 2;
    if (sendmsg(server, &pong_msg, 0) != 4) return fail("sendmsg-server");
    memset(&recv_msg, 0, sizeof recv_msg);
    recv_msg.msg_iov = recv_iov;
    recv_msg.msg_iovlen = 2;
    n = recvmsg(client, &recv_msg, 0);
    if (n != 4 || memcmp(part_a, "po", 2) != 0 || memcmp(part_b, "ng", 2) != 0)
        return fail("recvmsg-client");

    int udp_server = socket(AF_INET, SOCK_DGRAM, 0);
    if (udp_server < 0) return fail("socket-udp-server");
    struct sockaddr_in udp_addr = addr;
    udp_addr.sin_port = htons(UDP_PORT);
    if (bind(udp_server, (struct sockaddr *)&udp_addr, sizeof udp_addr) < 0)
        return fail("bind-udp");
    option_len = sizeof option;
    if (getsockopt(udp_server, SOL_SOCKET, SO_TYPE, &option, &option_len) < 0 ||
        option != SOCK_DGRAM)
        return fail("getsockopt-type-udp");

    int udp_client = socket(AF_INET, SOCK_DGRAM, 0);
    if (udp_client < 0) return fail("socket-udp-client");
    if (sendto(udp_client, "udp", 3, 0, (struct sockaddr *)&udp_addr, sizeof udp_addr) != 3)
        return fail("sendto-udp");

    struct sockaddr_in from;
    socklen_t from_len = sizeof from;
    n = recvfrom(udp_server, buffer, sizeof buffer, 0, (struct sockaddr *)&from, &from_len);
    if (n != 3 || memcmp(buffer, "udp", 3) != 0) return fail("recvfrom-udp");
    if (from.sin_family != AF_INET || from.sin_addr.s_addr != htonl(0x7f000001) ||
        ntohs(from.sin_port) == 0)
        return fail("recvfrom-address");

    if (sendto(udp_client, "msg", 3, 0, (struct sockaddr *)&udp_addr, sizeof udp_addr) != 3)
        return fail("sendto-udp-msg");
    struct sockaddr_in msg_from;
    char udp_part[3];
    struct iovec udp_iov = {udp_part, sizeof udp_part};
    struct msghdr udp_msg;
    memset(&udp_msg, 0, sizeof udp_msg);
    udp_msg.msg_name = &msg_from;
    udp_msg.msg_namelen = sizeof msg_from;
    udp_msg.msg_iov = &udp_iov;
    udp_msg.msg_iovlen = 1;
    n = recvmsg(udp_server, &udp_msg, 0);
    if (n != 3 || memcmp(udp_part, "msg", 3) != 0) return fail("recvmsg-udp");
    if (udp_msg.msg_namelen < sizeof(struct sockaddr_in) ||
        msg_from.sin_addr.s_addr != htonl(0x7f000001) || ntohs(msg_from.sin_port) == 0)
        return fail("recvmsg-udp-address");

    /* H10.6: IPv6 loopback (::1) through AF_INET6 sockets. */
    int listener6 = socket(AF_INET6, SOCK_STREAM, 0);
    if (listener6 < 0) return fail("socket6-listener");
    struct sockaddr_in6 addr6;
    memset(&addr6, 0, sizeof addr6);
    addr6.sin6_family = AF_INET6;
    addr6.sin6_port = htons(TCP6_PORT);
    if (inet_pton(AF_INET6, "::1", &addr6.sin6_addr) != 1) return fail("inet-pton6");
    if (bind(listener6, (struct sockaddr *)&addr6, sizeof addr6) < 0) return fail("bind6");
    if (listen(listener6, 4) < 0) return fail("listen6");

    option_len = sizeof option;
    if (getsockopt(listener6, SOL_SOCKET, SO_DOMAIN, &option, &option_len) < 0 ||
        option != AF_INET6)
        return fail("getsockopt-domain6");

    struct sockaddr_in6 bound6;
    socklen_t bound6_len = sizeof bound6;
    if (getsockname(listener6, (struct sockaddr *)&bound6, &bound6_len) < 0)
        return fail("getsockname6");
    if (bound6.sin6_family != AF_INET6 || ntohs(bound6.sin6_port) != TCP6_PORT ||
        bound6_len != sizeof(struct sockaddr_in6))
        return fail("getsockname6-value");

    int client6 = socket(AF_INET6, SOCK_STREAM, 0);
    if (client6 < 0) return fail("socket6-client");
    if (connect(client6, (struct sockaddr *)&addr6, sizeof addr6) < 0) return fail("connect6");

    struct sockaddr_in6 peer6;
    socklen_t peer6_len = sizeof peer6;
    int server6 = accept(listener6, (struct sockaddr *)&peer6, &peer6_len);
    if (server6 < 0) return fail("accept6");
    if (peer6_len != sizeof(struct sockaddr_in6) || peer6.sin6_family != AF_INET6 ||
        memcmp(&peer6.sin6_addr, &addr6.sin6_addr, sizeof addr6.sin6_addr) != 0 ||
        ntohs(peer6.sin6_port) == 0)
        return fail("accept6-address");

    if (send(client6, "v6", 2, 0) != 2) return fail("send6");
    n = recv(server6, buffer, sizeof buffer, 0);
    if (n != 2 || memcmp(buffer, "v6", 2) != 0) return fail("recv6");
    if (send(server6, "ok", 2, 0) != 2) return fail("send6-server");
    n = recv(client6, buffer, sizeof buffer, 0);
    if (n != 2 || memcmp(buffer, "ok", 2) != 0) return fail("recv6-client");

    int udp_server6 = socket(AF_INET6, SOCK_DGRAM, 0);
    if (udp_server6 < 0) return fail("socket6-udp");
    struct sockaddr_in6 udp6 = addr6;
    udp6.sin6_port = htons(UDP6_PORT);
    if (bind(udp_server6, (struct sockaddr *)&udp6, sizeof udp6) < 0)
        return fail("bind6-udp");

    int udp_client6 = socket(AF_INET6, SOCK_DGRAM, 0);
    if (udp_client6 < 0) return fail("socket6-udp-client");
    if (sendto(udp_client6, "v6d", 3, 0, (struct sockaddr *)&udp6, sizeof udp6) != 3)
        return fail("sendto6-udp");

    struct sockaddr_in6 from6;
    socklen_t from6_len = sizeof from6;
    n = recvfrom(udp_server6, buffer, sizeof buffer, 0, (struct sockaddr *)&from6, &from6_len);
    if (n != 3 || memcmp(buffer, "v6d", 3) != 0) return fail("recvfrom6-udp");
    if (from6.sin6_family != AF_INET6 ||
        memcmp(&from6.sin6_addr, &addr6.sin6_addr, sizeof addr6.sin6_addr) != 0)
        return fail("recvfrom6-address");

    /* A socket of one family must reject the other family's address. */
    int mixed = socket(AF_INET, SOCK_STREAM, 0);
    errno = 0;
    if (connect(mixed, (struct sockaddr *)&addr6, sizeof addr6) >= 0 ||
        (errno != EINVAL && errno != EAFNOSUPPORT))
        return fail("connect-family-mismatch");
    close(mixed);

    close(server);
    close(client);
    close(listener);
    close(udp_server);
    close(udp_client);
    close(server6);
    close(client6);
    close(listener6);
    close(udp_server6);
    close(udp_client6);
    printf("NET-SERVER-OK tcp=127.0.0.1:%d udp=127.0.0.1:%d tcp6=[::1]:%d udp6=[::1]:%d\n",
           TCP_PORT, UDP_PORT, TCP6_PORT, UDP6_PORT);
    return 0;
}
