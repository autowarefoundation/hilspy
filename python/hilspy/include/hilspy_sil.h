/* Run embedded code, built for this computer, as an ECU of hilspy (ecu://).
 *
 * hilspy starts the program (the "command" of an ECU in system.json) and
 * holds the time: it moves only inside hils_tick(). Call these functions from
 * the board functions you replace for the computer: the time, the periodic
 * start of tasks, the buses, digital and analog inputs. The code above them stays
 * as it is on the target.
 *
 * In one C file of the program, before any other #include:
 *
 *     #define HILSPY_SIL_IMPLEMENTATION
 *     #include "hilspy_sil.h"
 *
 * POSIX only (Linux, macOS). Not thread-safe: use it from one thread.
 */
#if defined(HILSPY_SIL_IMPLEMENTATION) && !defined(_POSIX_C_SOURCE) && !defined(_GNU_SOURCE)
#define _POSIX_C_SOURCE 200809L
#endif

#ifndef HILSPY_SIL_H
#define HILSPY_SIL_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    uint32_t id;
    uint8_t extended; /* a 29-bit identifier */
    uint8_t fd;       /* CAN FD */
    uint8_t brs;      /* CAN FD: bit rate switch */
    uint8_t len;      /* bytes of data: up to 8, up to 64 in CAN FD */
    uint8_t data[64];
} hils_can_frame;

/* A whole LIN frame, the header with the response. */
typedef struct {
    uint8_t id;           /* 0..63, without the parity bits */
    uint8_t classic;      /* the classic checksum, not the enhanced one */
    uint8_t checksum_bad; /* received with a wrong checksum; ignored in sending */
    uint8_t len;          /* up to 8 */
    uint8_t data[8];
} hils_lin_frame;

enum { HILS_FLEXRAY_A = 1, HILS_FLEXRAY_B = 2, HILS_FLEXRAY_AB = 3 };

typedef struct {
    uint16_t slot;    /* 1..2047 */
    uint8_t cycle;    /* 0..63 */
    uint8_t channels; /* HILS_FLEXRAY_... */
    uint8_t len;      /* even, up to 254 */
    uint8_t data[254];
} hils_flexray_frame;

/* End the step and wait for the next one. 1: the time has moved on, run what
 * is due. 0: the simulation is over; leave with exit() or a return from
 * main(), so that a coverage tool writes its data. */
int hils_tick(void);

/* The time of the step, from the start of the simulation. The first step is
 * one step length after 0. */
uint64_t hils_now_ns(void);

/* The functions below take a bus by its place in the "buses" of the ECU,
 * from 0. The kind of the frames is that of the bus.
 *
 * ..._receive: the next frame the step brought: 1, or 0 if there is none
 * left. What is not taken stays.
 * ..._send: send a frame at the end of the step: 1, or 0 if it is not a valid
 * one. */
int hils_can_receive(unsigned bus, hils_can_frame *frame);
int hils_can_send(unsigned bus, const hils_can_frame *frame);
int hils_lin_receive(unsigned bus, hils_lin_frame *frame);
int hils_lin_send(unsigned bus, const hils_lin_frame *frame);
int hils_flexray_receive(unsigned bus, hils_flexray_frame *frame);
int hils_flexray_send(unsigned bus, const hils_flexray_frame *frame);

/* Bytes, for all else: a UDP datagram, what came over TCP or a serial line.
 * hils_receive gives how many bytes it has put into the buffer, or -1 if
 * there is nothing left. It never joins two datagrams; the rest of one that
 * does not fit comes next, so give 65535 bytes room to get them whole. */
long hils_receive(unsigned bus, void *buffer, size_t size);
int hils_send(unsigned bus, const void *data, size_t len);

/* An input that is not on a bus (a switch, a voltage), one of the "start"
 * values of the ECU: true is 1. `otherwise` if hilspy knows no such input. */
double hils_input(const char *name, double otherwise);

/* A line in hilspy's log (ecu.log), like printf. */
void hils_log(const char *format, ...);

#ifdef __cplusplus
}
#endif
#endif /* HILSPY_SIL_H */

#if defined(HILSPY_SIL_IMPLEMENTATION) && !defined(HILSPY_SIL_IMPLEMENTED)
#define HILSPY_SIL_IMPLEMENTED

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

/* A frame of any kind: what its header has, in the order of the protocol. */
typedef struct hils__packet {
    struct hils__packet *next;
    unsigned bus;
    char kind; /* the first letter of "can", "lin", "flexray", "bytes" */
    unsigned long header[3];
    char flags[8];
    uint8_t *data;
    size_t len;
} hils__packet;

typedef struct {
    char name[256];
    double value;
} hils__value;

static struct {
    FILE *in, *out;
    uint64_t now;
    int over;
    hils__packet *received, **last; /* a list, and where to append to it */
    hils__value *inputs;
    size_t input_count;
} hils__;

static void hils__fail(const char *what) {
    fprintf(stderr, "hilspy_sil: %s\n", what);
    exit(2);
}

static void *hils__grow(void *p, size_t size) {
    p = realloc(p, size);
    if (!p) hils__fail("out of memory");
    return p;
}

static void hils__connect(void) {
    const char *path = getenv("HILSPY_SIL");
    struct sockaddr_un address;
    int fd, copy;
    if (!path) hils__fail("not started by hilspy (HILSPY_SIL is not set)");
    memset(&address, 0, sizeof address);
    address.sun_family = AF_UNIX;
    if (strlen(path) >= sizeof address.sun_path) hils__fail("the socket's path is too long");
    strcpy(address.sun_path, path);
    fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0 || connect(fd, (struct sockaddr *)&address, sizeof address) != 0)
        hils__fail("cannot connect to hilspy");
    copy = dup(fd);
    hils__.in = fdopen(fd, "r");
    hils__.out = copy < 0 ? NULL : fdopen(copy, "w");
    if (!hils__.in || !hils__.out) hils__fail("cannot use the connection to hilspy");
    fputs("HELLO 1\n", hils__.out);
}

static int hils__digit(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    return -1;
}

static void hils__take_frame(const char *text) {
    hils__packet p, *copy;
    char kind[8];
    const char *hex;
    size_t i;
    int n = 0;
    memset(&p, 0, sizeof p);
    if (sscanf(text, "%u %7s%n", &p.bus, kind, &n) < 2) return;
    text += n;
    p.kind = kind[0];
    n = 0;
    if (p.kind == 'c' || p.kind == 'l') sscanf(text, "%lx %7s%n", &p.header[0], p.flags, &n);
    if (p.kind == 'f')
        sscanf(text, "%lu %lu %lu%n", &p.header[0], &p.header[1], &p.header[2], &n);
    hex = text + n;
    while (*hex == ' ') hex++;
    while (hils__digit(hex[p.len]) >= 0) p.len++;
    p.len /= 2;
    p.data = (uint8_t *)hils__grow(NULL, p.len + 1);
    for (i = 0; i < p.len; i++)
        p.data[i] = (uint8_t)(hils__digit(hex[2 * i]) << 4 | hils__digit(hex[2 * i + 1]));
    copy = (hils__packet *)hils__grow(NULL, sizeof p);
    *copy = p;
    if (!hils__.received) hils__.last = &hils__.received;
    *hils__.last = copy;
    hils__.last = &copy->next;
}

static hils__value *hils__find_input(const char *name) {
    size_t i;
    for (i = 0; i < hils__.input_count; i++)
        if (strcmp(hils__.inputs[i].name, name) == 0) return hils__.inputs + i;
    return NULL;
}

static void hils__take_input(const char *text) {
    hils__value v, *known;
    if (sscanf(text, "%255s %lf", v.name, &v.value) != 2) return;
    known = hils__find_input(v.name);
    if (known) {
        known->value = v.value;
        return;
    }
    hils__.inputs = (hils__value *)hils__grow(hils__.inputs,
                                              (hils__.input_count + 1) * sizeof *hils__.inputs);
    hils__.inputs[hils__.input_count++] = v;
}

int hils_tick(void) {
    static char *line;
    static size_t size;
    if (hils__.over) return 0;
    if (!hils__.in)
        hils__connect();
    else
        fputs("DONE\n", hils__.out);
    fflush(hils__.out);
    while (getline(&line, &size, hils__.in) > 0) {
        if (strncmp(line, "STEP ", 5) == 0) {
            hils__.now = strtoull(line + 5, NULL, 10);
            return 1;
        }
        if (strncmp(line, "RX ", 3) == 0) hils__take_frame(line + 3);
        if (strncmp(line, "SET ", 4) == 0) hils__take_input(line + 4);
    }
    hils__.over = 1;
    return 0;
}

uint64_t hils_now_ns(void) { return hils__.now; }

/* Where the next packet of a bus hangs in the list, or NULL. */
static hils__packet **hils__next(unsigned bus, char kind) {
    hils__packet **p;
    for (p = &hils__.received; *p; p = &(*p)->next)
        if ((*p)->bus == bus && (*p)->kind == kind) return p;
    return NULL;
}

/* Take the data of a packet and remove it. */
static uint8_t hils__take(hils__packet **at, uint8_t *data, size_t room) {
    hils__packet *p = *at;
    size_t len = p->len < room ? p->len : room;
    memcpy(data, p->data, len);
    *at = p->next;
    if (hils__.last == &p->next) hils__.last = at;
    free(p->data);
    free(p);
    return (uint8_t)len;
}

static int hils__put(const uint8_t *data, size_t len) {
    static const char digits[] = "0123456789abcdef";
    size_t i;
    fputc(' ', hils__.out);
    for (i = 0; i < len; i++) {
        fputc(digits[data[i] >> 4], hils__.out);
        fputc(digits[data[i] & 15], hils__.out);
    }
    fputc('\n', hils__.out);
    return 1;
}

static int hils__can_put(void) { return hils__.out && !hils__.over; }

int hils_can_receive(unsigned bus, hils_can_frame *frame) {
    hils__packet **p = hils__next(bus, 'c');
    if (!p) return 0;
    memset(frame, 0, sizeof *frame);
    frame->id = (uint32_t)(*p)->header[0];
    frame->extended = strchr((*p)->flags, 'x') != NULL;
    frame->fd = strchr((*p)->flags, 'f') != NULL;
    frame->brs = strchr((*p)->flags, 'b') != NULL;
    frame->len = hils__take(p, frame->data, sizeof frame->data);
    return 1;
}

int hils_can_send(unsigned bus, const hils_can_frame *frame) {
    if (!hils__can_put() || frame->len > (frame->fd ? 64 : 8) ||
        frame->id > (frame->extended ? 0x1FFFFFFFu : 0x7FFu))
        return 0;
    fprintf(hils__.out, "TX %u can %lx -%s%s%s", bus, (unsigned long)frame->id,
            frame->extended ? "x" : "", frame->fd ? "f" : "", frame->fd && frame->brs ? "b" : "");
    return hils__put(frame->data, frame->len);
}

int hils_lin_receive(unsigned bus, hils_lin_frame *frame) {
    hils__packet **p = hils__next(bus, 'l');
    if (!p) return 0;
    memset(frame, 0, sizeof *frame);
    frame->id = (uint8_t)(*p)->header[0];
    frame->classic = strchr((*p)->flags, 'c') != NULL;
    frame->checksum_bad = strchr((*p)->flags, 'b') != NULL;
    frame->len = hils__take(p, frame->data, sizeof frame->data);
    return 1;
}

int hils_lin_send(unsigned bus, const hils_lin_frame *frame) {
    if (!hils__can_put() || frame->len > 8 || frame->id > 63) return 0;
    fprintf(hils__.out, "TX %u lin %x -%s", bus, (unsigned)frame->id, frame->classic ? "c" : "");
    return hils__put(frame->data, frame->len);
}

int hils_flexray_receive(unsigned bus, hils_flexray_frame *frame) {
    hils__packet **p = hils__next(bus, 'f');
    if (!p) return 0;
    memset(frame, 0, sizeof *frame);
    frame->slot = (uint16_t)(*p)->header[0];
    frame->cycle = (uint8_t)(*p)->header[1];
    frame->channels = (uint8_t)(*p)->header[2];
    frame->len = hils__take(p, frame->data, sizeof frame->data);
    return 1;
}

int hils_flexray_send(unsigned bus, const hils_flexray_frame *frame) {
    if (!hils__can_put() || frame->slot < 1 || frame->slot > 2047 || frame->cycle > 63 ||
        frame->channels < 1 || frame->channels > 3 || frame->len > 254 || frame->len % 2)
        return 0;
    fprintf(hils__.out, "TX %u flexray %u %u %u", bus, (unsigned)frame->slot,
            (unsigned)frame->cycle, (unsigned)frame->channels);
    return hils__put(frame->data, frame->len);
}

long hils_receive(unsigned bus, void *buffer, size_t size) {
    hils__packet **p = hils__next(bus, 'b');
    if (!p) return -1;
    if ((*p)->len > size) {
        memcpy(buffer, (*p)->data, size);
        (*p)->len -= size;
        memmove((*p)->data, (*p)->data + size, (*p)->len);
        return (long)size;
    }
    size = (*p)->len;
    hils__take(p, (uint8_t *)buffer, size);
    return (long)size;
}

int hils_send(unsigned bus, const void *data, size_t len) {
    if (!hils__can_put()) return 0;
    fprintf(hils__.out, "TX %u bytes", bus);
    return hils__put((const uint8_t *)data, len);
}

double hils_input(const char *name, double otherwise) {
    hils__value *v = hils__find_input(name);
    return v ? v->value : otherwise;
}

void hils_log(const char *format, ...) {
    char text[1024], *c;
    va_list arguments;
    va_start(arguments, format);
    vsnprintf(text, sizeof text, format, arguments);
    va_end(arguments);
    for (c = text; *c; c++)
        if (*c == '\n' || *c == '\r') *c = ' ';
    if (hils__.out && !hils__.over) fprintf(hils__.out, "LOG %s\n", text);
}

#endif /* HILSPY_SIL_IMPLEMENTATION */
