/* The tasks of the brake ECU. */
#include "brake.h"
#include "hal.h"

#define ID_BRAKE_STATE 0x300u

int main(void) {
    for (uint32_t tick = 0;; tick++) {
        uint16_t id;
        uint8_t data[8], length;

        hal_wait_tick();
        while (hal_can_receive(&id, data, &length))
            brake_on_frame(hal_time_ms(), id, data, length);
        brake_control(hal_time_ms(), hal_pressure_fault());
        if (tick % 2 == 0) {
            brake_state_frame(data);
            hal_can_send(ID_BRAKE_STATE, data, 2);
        }
    }
}
