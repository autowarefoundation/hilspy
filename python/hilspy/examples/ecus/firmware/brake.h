#ifndef BRAKE_H
#define BRAKE_H

#include <stdbool.h>
#include <stdint.h>

/* Take a frame of the bus. */
void brake_on_frame(uint32_t now, uint16_t id, const uint8_t *data, uint8_t length);

/* Every 10 ms: control the pressure. */
void brake_control(uint32_t now, bool pressure_fault);

/* Every 20 ms: the frame BrakeState. */
void brake_state_frame(uint8_t data[2]);

#endif
