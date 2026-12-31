/* The brake's control: builds and releases pressure, holds the vehicle at
 * rest. The same behaviour as brake.chart.json, written the way embedded code
 * is: integers in the units of the bus and times in milliseconds.
 *
 * -DBRAKE_BUG=1..5 builds in one of five bugs of a kind seen in such code, to
 * show how the comparison with the chart finds them. 0 is the right code. */
#include "brake.h"

#ifndef BRAKE_BUG
#define BRAKE_BUG 0
#endif

#define ID_VEHICLE_STATE 0x100u
#define ID_DRIVE_REQUEST 0x200u

/* Pressure and demand: 0.5 bar. Speed: 0.01 km/h. */
#define BAR(x) ((uint8_t)((x) * 2))
#define RATE BAR(3) /* per 10 ms: 300 bar/s */
#define SPEED_AT_REST 10u

#if BRAKE_BUG == 1 /* the timeout was meant in ticks of 10 ms, not in ms */
#define REQUEST_TIMEOUT_MS (100u * 10u)
#else
#define REQUEST_TIMEOUT_MS 100u
#endif
#define FAULT_TIME_MS 500u

typedef enum { RELEASED, APPLYING, HOLDING, FAULT } status_t;

static status_t status = RELEASED;
static uint8_t pressure;
static uint16_t speed;
static uint8_t request;
static bool requested; /* a request has come at all */
static uint32_t request_at;
static uint32_t fault_at;

void brake_on_frame(uint32_t now, uint16_t id, const uint8_t *data, uint8_t length) {
    if (id == ID_VEHICLE_STATE && length >= 2) {
#if BRAKE_BUG == 2 /* the high byte is lost */
        speed = data[0];
#else
        speed = (uint16_t)(data[0] | data[1] << 8);
#endif
    } else if (id == ID_DRIVE_REQUEST && length >= 3) {
        request = data[2];
        requested = true;
        request_at = now;
    }
}

void brake_control(uint32_t now, bool pressure_fault) {
    uint8_t demand;

    if (status == FAULT) {
        if (!pressure_fault && now - fault_at >= FAULT_TIME_MS) status = RELEASED;
        return;
    }
    if (pressure_fault) {
#if BRAKE_BUG == 3 /* only the first fault starts the timer */
        if (fault_at == 0) fault_at = now;
#else
        fault_at = now;
#endif
        status = FAULT;
        pressure = 0;
        return;
    }

    demand = requested && now - request_at <= REQUEST_TIMEOUT_MS ? request : 0;
    if (demand > pressure) {
        pressure = (uint8_t)(demand - pressure > RATE ? pressure + RATE : demand);
    } else {
#if BRAKE_BUG == 4 /* below RATE the unsigned pressure wraps around */
        pressure = (uint8_t)(pressure > demand ? pressure - RATE : demand);
#else
        pressure = (uint8_t)(pressure - demand > RATE ? pressure - RATE : demand);
#endif
    }

    switch (status) {
    case RELEASED:
        if (demand > BAR(1)) status = APPLYING;
        break;
    case APPLYING:
        if (demand <= BAR(1) && pressure < BAR(1))
            status = RELEASED;
        else if (speed < SPEED_AT_REST && pressure > BAR(20))
            status = HOLDING;
        break;
    case HOLDING:
        if (demand <= BAR(1)) status = RELEASED;
        break;
    case FAULT:
        break;
    }
}

void brake_state_frame(uint8_t data[2]) {
    data[0] = pressure;
#if BRAKE_BUG == 5 /* the status is a bit too far to the left */
    data[1] = (uint8_t)(status << 1);
#else
    data[1] = (uint8_t)status;
#endif
}
