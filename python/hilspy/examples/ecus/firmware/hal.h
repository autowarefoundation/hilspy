/* The board, as the application sees it. The target has its own hal.c on its
 * registers and its RTOS; hal_sil.c replaces it on a computer. */
#ifndef HAL_H
#define HAL_H

#include <stdbool.h>
#include <stdint.h>

/* Milliseconds since the start; wraps around. */
uint32_t hal_time_ms(void);

/* Sleep until the next 10 ms tick of the scheduler. */
void hal_wait_tick(void);

bool hal_can_send(uint16_t id, const uint8_t *data, uint8_t length);
bool hal_can_receive(uint16_t *id, uint8_t data[8], uint8_t *length);

/* The pressure sensor's fault line. */
bool hal_pressure_fault(void);

#endif
