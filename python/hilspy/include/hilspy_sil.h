/* Run embedded code, built for this computer, as an ECU of hilspy (ecu://).
 *
 * hilspy starts the program (the "command" of an ECU in system.json) and
 * holds the time: it moves only inside hils_tick(). Call these functions from
 * the board functions you replace for the computer: the time, the periodic
 * start of tasks, CAN, digital and analog inputs. The code above them stays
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

/* End the step and wait for the next one. 1: the time has moved on, run what
 * is due. 0: the simulation is over; leave with exit() or a return from
 * main(), so that a coverage tool writes its data. */
int hils_tick(void);

/* The time of the step, from the start of the simulation. The first step is
 * one step length after 0. */
uint64_t hils_now_ns(void);

/* The next frame the step brought on a bus (its place in the "buses" of the
 * ECU, from 0): 1, or 0 if there is none left. What is not taken stays. */
int hils_can_receive(unsigned bus, hils_can_frame *frame);

/* Send a frame at the end of the step: 1, or 0 if it is not a CAN frame. */
int hils_can_send(unsigned bus, const hils_can_frame *frame);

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

typedef struct {
    unsigned bus;
    hils_can_frame frame;
} hils__received;

typedef struct {
    char name[256];
    double value;
} hils__value;

static struct {
    FILE *in, *out;
    uint64_t now;
    int over;
    hils__received *received;
    size_t count, room;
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

static void hils__take_frame(const char *text) {
    hils__received r;
    char flags[8], hex[129] = "";
    unsigned long id;
    size_t i, n;
    memset(&r, 0, sizeof r);
    if (sscanf(text, "%u %lx %7s %128s", &r.bus, &id, flags, hex) < 3) return;
    r.frame.id = (uint32_t)id;
    r.frame.extended = strchr(flags, 'x') != NULL;
    r.frame.fd = strchr(flags, 'f') != NULL;
    r.frame.brs = strchr(flags, 'b') != NULL;
    n = strlen(hex) / 2;
    for (i = 0; i < n; i++) {
        unsigned byte = 0;
        sscanf(hex + 2 * i, "%2x", &byte);
        r.frame.data[i] = (uint8_t)byte;
    }
    r.frame.len = (uint8_t)n;
    if (hils__.count == hils__.room) {
        hils__.room = hils__.room ? 2 * hils__.room : 64;
        hils__.received = (hils__received *)hils__grow(hils__.received,
                                                       hils__.room * sizeof *hils__.received);
    }
    hils__.received[hils__.count++] = r;
}

static void hils__take_input(const char *text) {
    hils__value v;
    size_t i;
    if (sscanf(text, "%255s %lf", v.name, &v.value) != 2) return;
    for (i = 0; i < hils__.input_count; i++) {
        if (strcmp(hils__.inputs[i].name, v.name) == 0) {
            hils__.inputs[i].value = v.value;
            return;
        }
    }
    hils__.inputs = (hils__value *)hils__grow(hils__.inputs, (i + 1) * sizeof *hils__.inputs);
    hils__.inputs[hils__.input_count++] = v;
}

int hils_tick(void) {
    char line[512];
    if (hils__.over) return 0;
    if (!hils__.in)
        hils__connect();
    else
        fputs("DONE\n", hils__.out);
    fflush(hils__.out);
    while (fgets(line, sizeof line, hils__.in)) {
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

int hils_can_receive(unsigned bus, hils_can_frame *frame) {
    size_t i;
    for (i = 0; i < hils__.count; i++) {
        if (hils__.received[i].bus == bus) {
            *frame = hils__.received[i].frame;
            hils__.count--;
            memmove(hils__.received + i, hils__.received + i + 1,
                    (hils__.count - i) * sizeof *hils__.received);
            return 1;
        }
    }
    return 0;
}

int hils_can_send(unsigned bus, const hils_can_frame *frame) {
    size_t i;
    if (!hils__.out || hils__.over) return 0;
    if (frame->len > (frame->fd ? 64 : 8) || frame->id > (frame->extended ? 0x1FFFFFFFu : 0x7FFu))
        return 0;
    fprintf(hils__.out, "TX %u %lx -%s%s%s ", bus, (unsigned long)frame->id,
            frame->extended ? "x" : "", frame->fd ? "f" : "", frame->fd && frame->brs ? "b" : "");
    for (i = 0; i < frame->len; i++) fprintf(hils__.out, "%02x", frame->data[i]);
    fputc('\n', hils__.out);
    return 1;
}

double hils_input(const char *name, double otherwise) {
    size_t i;
    for (i = 0; i < hils__.input_count; i++)
        if (strcmp(hils__.inputs[i].name, name) == 0) return hils__.inputs[i].value;
    return otherwise;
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
