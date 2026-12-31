/* hal.h for software in the loop: hilspy holds the time, the bus and the
 * inputs. This file is all that differs from the target. */
#define HILSPY_SIL_IMPLEMENTATION
#include "hilspy_sil.h"

#include <stdlib.h>
#include <string.h>

#include "hal.h"

uint32_t hal_time_ms(void) { return (uint32_t)(hils_now_ns() / 1000000u); }

void hal_wait_tick(void) {
    if (!hils_tick()) exit(0);
}

bool hal_can_send(uint16_t id, const uint8_t *data, uint8_t length) {
    hils_can_frame frame = {.id = id, .len = length};
    if (length > 8) return false;
    memcpy(frame.data, data, length);
    return hils_can_send(0, &frame) != 0;
}

bool hal_can_receive(uint16_t *id, uint8_t data[8], uint8_t *length) {
    hils_can_frame frame;
    while (hils_can_receive(0, &frame)) {
        /* The controller of the target takes classic frames with 11 bits only. */
        if (frame.extended || frame.fd) continue;
        *id = (uint16_t)frame.id;
        *length = frame.len;
        memcpy(data, frame.data, frame.len);
        return true;
    }
    return false;
}

bool hal_pressure_fault(void) { return hils_input("broken", 0.0) != 0.0; }
