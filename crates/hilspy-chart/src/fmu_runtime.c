/* The FMI 3.0 co-simulation interface of a state chart, included by the
 * generated chart.c after `Model`, `variables`, `chart_init` and `chart_run`.
 * Written by hilspy (Apache-2.0). */

#ifdef H_FUEL
/* In a browser nothing interrupts code: the compiler (trace-pc-guard) has each
 * branch call this, and a step that takes more than H_FUEL of them ends the
 * program. WebAssembly has no return address to tell the places apart. */
void h_stuck(void);
static uint32_t h_left = H_FUEL;
#define H_REFUEL() (h_left = H_FUEL)
#ifdef H_COVER
FMI3_Export unsigned char h_cover[H_COVER];
#endif
__attribute__((no_sanitize("coverage")))
void __sanitizer_cov_trace_pc_guard_init(uint32_t *start, uint32_t *stop) {
    for (uint32_t n = 0; start < stop; start++) *start = n++;
}
__attribute__((no_sanitize("coverage")))
void __sanitizer_cov_trace_pc_guard(uint32_t *place) {
#ifdef H_COVER
    h_cover[*place % H_COVER] = 1;
#else
    (void)place;
#endif
    if (h_left-- == 0) h_stuck();
}
#else
#define H_REFUEL() ((void)0)
#endif

#if defined(H_COVER) && !defined(H_FUEL)
/* For a search for inputs: the compiler (-fsanitize-coverage=trace-pc) has
 * each branch of the code call this, which notes the place it was called at. */
#if defined(__has_attribute)
#if __has_attribute(no_sanitize_coverage)
#define H_NO_COVER __attribute__((no_sanitize_coverage))
#endif
#endif
#ifndef H_NO_COVER
#define H_NO_COVER __attribute__((no_sanitize("coverage")))
#endif
FMI3_Export unsigned char h_cover[H_COVER];
H_NO_COVER void __sanitizer_cov_trace_pc(void) {
    uintptr_t from = (uintptr_t)__builtin_return_address(0);
    h_cover[(from - (uintptr_t)__sanitizer_cov_trace_pc) % H_COVER] = 1;
}
#endif

/* Another state (none: a new one) for `m`, which keeps its logger. */
static void h_replace(Model *m, const Model *by) {
    Model old = *m;
    if (by) *m = *by;
    else memset(m, 0, sizeof *m);
    m->log = old.log;
    m->env = old.env;
    m->events = old.events;
}

/* A function of FMI that a chart has no use for. */
#define H_REFUSE(NAME, ...) \
    fmi3Status NAME(__VA_ARGS__) { return fmi3Error; }

const char *fmi3GetVersion(void) { return fmi3Version; }

/* No category means all of them. */
fmi3Status fmi3SetDebugLogging(fmi3Instance i, fmi3Boolean on, size_t n, const fmi3String c[]) {
    Model *m = (Model *)i;
    if (m == NULL) return fmi3Error;
    if (n == 0) m->events = on;
    for (size_t k = 0; k < n; k++) {
        if (c[k] != NULL && strcmp(c[k], "logEvents") == 0) m->events = on;
    }
    return fmi3OK;
}

fmi3Instance fmi3InstantiateCoSimulation(
    fmi3String name, fmi3String token, fmi3String resources, fmi3Boolean visible,
    fmi3Boolean logging, fmi3Boolean event_mode, fmi3Boolean early_return,
    const fmi3ValueReference required[], size_t n_required, fmi3InstanceEnvironment env,
    fmi3LogMessageCallback log, fmi3IntermediateUpdateCallback update) {
    (void)name; (void)resources; (void)visible; (void)event_mode;
    (void)early_return; (void)required; (void)n_required; (void)update;
    if (token == NULL || strcmp(token, H_TOKEN) != 0) {
        if (log) log(env, fmi3Error, "logStatusError", "wrong instantiationToken");
        return NULL;
    }
    Model *m = (Model *)calloc(1, sizeof *m);
    if (m == NULL) return NULL;
    m->log = log;
    m->env = env;
    m->events = logging;
    chart_defaults(m);
    return m;
}

fmi3Instance fmi3InstantiateModelExchange(
    fmi3String name, fmi3String token, fmi3String resources, fmi3Boolean visible,
    fmi3Boolean logging, fmi3InstanceEnvironment env, fmi3LogMessageCallback log) {
    (void)name; (void)token; (void)resources; (void)visible; (void)logging; (void)env; (void)log;
    return NULL;
}

fmi3Instance fmi3InstantiateScheduledExecution(
    fmi3String name, fmi3String token, fmi3String resources, fmi3Boolean visible,
    fmi3Boolean logging, fmi3InstanceEnvironment env, fmi3LogMessageCallback log,
    fmi3ClockUpdateCallback update, fmi3LockPreemptionCallback lock,
    fmi3UnlockPreemptionCallback unlock) {
    (void)name; (void)token; (void)resources; (void)visible; (void)logging; (void)env; (void)log;
    (void)update; (void)lock; (void)unlock;
    return NULL;
}

void fmi3FreeInstance(fmi3Instance i) { free(i); }

fmi3Status fmi3EnterInitializationMode(
    fmi3Instance i, fmi3Boolean tolerance_defined, fmi3Float64 tolerance, fmi3Float64 start,
    fmi3Boolean stop_defined, fmi3Float64 stop) {
    Model *m = (Model *)i;
    (void)tolerance_defined; (void)tolerance; (void)stop_defined; (void)stop;
    if (m == NULL) return fmi3Error;
    m->start = start;
    m->time = start;
    return fmi3OK;
}

fmi3Status fmi3ExitInitializationMode(fmi3Instance i) {
    Model *m = (Model *)i;
    if (m == NULL) return fmi3Error;
    H_REFUEL();
    chart_init(m);
    return fmi3OK;
}

H_REFUSE(fmi3EnterEventMode, fmi3Instance i)
H_REFUSE(fmi3EnterStepMode, fmi3Instance i)
fmi3Status fmi3Terminate(fmi3Instance i) { return i == NULL ? fmi3Error : fmi3OK; }

fmi3Status fmi3Reset(fmi3Instance i) {
    if (i == NULL) return fmi3Error;
    h_replace((Model *)i, NULL);
    chart_defaults((Model *)i);
    return fmi3OK;
}

fmi3Status fmi3DoStep(
    fmi3Instance i, fmi3Float64 t, fmi3Float64 h, fmi3Boolean no_rollback,
    fmi3Boolean *event_needed, fmi3Boolean *terminate, fmi3Boolean *early, fmi3Float64 *last) {
    Model *m = (Model *)i;
    (void)no_rollback;
    if (m == NULL || !(h > 0)) return fmi3Error;
    H_REFUEL();
    /* Every run of the chart due up to the end of the step. */
    for (;;) {
        double due = m->start + (double)(m->runs + 1) * H_STEP;
        if (due > t + h + H_STEP * 1e-6) break;
        m->runs++;
        m->time = due;
        chart_run(m);
    }
    m->time = t + h;
    if (event_needed) *event_needed = fmi3False;
    if (terminate) *terminate = fmi3False;
    if (early) *early = fmi3False;
    if (last) *last = t + h;
    return fmi3OK;
}

static void *h_find(Model *m, fmi3ValueReference vr, char type, bool set) {
    if (vr >= sizeof variables / sizeof *variables) return NULL;
    if (variables[vr].type != type || (set && !variables[vr].settable)) return NULL;
    return (char *)m + variables[vr].offset;
}

#define H_ACCESS(T, TAG)                                                                          \
    fmi3Status fmi3Get##T(fmi3Instance i, const fmi3ValueReference vr[], size_t n,                \
                          fmi3##T values[], size_t nv) {                                          \
        if (i == NULL || n != nv) return fmi3Error;                                            \
        for (size_t k = 0; k < n; k++) {                                                          \
            fmi3##T *p = (fmi3##T *)h_find((Model *)i, vr[k], TAG, false);                        \
            if (p == NULL) return fmi3Error;                                                      \
            values[k] = *p;                                                                       \
        }                                                                                         \
        return fmi3OK;                                                                            \
    }                                                                                             \
    fmi3Status fmi3Set##T(fmi3Instance i, const fmi3ValueReference vr[], size_t n,                \
                          const fmi3##T values[], size_t nv) {                                    \
        if (i == NULL || n != nv) return fmi3Error;                                            \
        for (size_t k = 0; k < n; k++) {                                                          \
            fmi3##T *p = (fmi3##T *)h_find((Model *)i, vr[k], TAG, true);                         \
            if (p == NULL) return fmi3Error;                                                      \
            *p = values[k];                                                                       \
        }                                                                                         \
        return fmi3OK;                                                                            \
    }

H_ACCESS(Float64, 'f')
H_ACCESS(Int32, 'i')
H_ACCESS(Int64, 'e')
H_ACCESS(Boolean, 'b')
/* No variable has these types, so any reference is refused. */
H_ACCESS(Float32, '-')
H_ACCESS(Int8, '-')
H_ACCESS(UInt8, '-')
H_ACCESS(Int16, '-')
H_ACCESS(UInt16, '-')
H_ACCESS(UInt32, '-')
H_ACCESS(UInt64, '-')
H_ACCESS(String, '-')

fmi3Status fmi3GetBinary(fmi3Instance i, const fmi3ValueReference vr[], size_t n, size_t sizes[],
                         fmi3Binary values[], size_t nv) {
    (void)i; (void)vr; (void)sizes; (void)values; (void)nv;
    return n ? fmi3Error : fmi3OK;
}
fmi3Status fmi3SetBinary(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                         const size_t sizes[], const fmi3Binary values[], size_t nv) {
    (void)i; (void)vr; (void)sizes; (void)values; (void)nv;
    return n ? fmi3Error : fmi3OK;
}
fmi3Status fmi3GetClock(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                        fmi3Clock values[]) {
    (void)i; (void)vr; (void)values;
    return n ? fmi3Error : fmi3OK;
}
fmi3Status fmi3SetClock(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                        const fmi3Clock values[]) {
    (void)i; (void)vr; (void)values;
    return n ? fmi3Error : fmi3OK;
}

H_REFUSE(fmi3GetNumberOfVariableDependencies, fmi3Instance i, fmi3ValueReference vr, size_t *n)
H_REFUSE(fmi3GetVariableDependencies, fmi3Instance i, fmi3ValueReference dependent, size_t e1[],
         fmi3ValueReference independents[], size_t e2[], fmi3DependencyKind kinds[], size_t n)

fmi3Status fmi3GetFMUState(fmi3Instance i, fmi3FMUState *state) {
    if (i == NULL || state == NULL) return fmi3Error;
    if (*state == NULL) *state = malloc(sizeof(Model));
    if (*state == NULL) return fmi3Error;
    memcpy(*state, i, sizeof(Model));
    return fmi3OK;
}
fmi3Status fmi3SetFMUState(fmi3Instance i, fmi3FMUState state) {
    Model *m = (Model *)i;
    if (m == NULL || state == NULL) return fmi3Error;
    h_replace(m, (const Model *)state);
    return fmi3OK;
}
fmi3Status fmi3FreeFMUState(fmi3Instance i, fmi3FMUState *state) {
    (void)i;
    if (state) {
        free(*state);
        *state = NULL;
    }
    return fmi3OK;
}
H_REFUSE(fmi3SerializedFMUStateSize, fmi3Instance i, fmi3FMUState s, size_t *n)
H_REFUSE(fmi3SerializeFMUState, fmi3Instance i, fmi3FMUState s, fmi3Byte b[], size_t n)
H_REFUSE(fmi3DeserializeFMUState, fmi3Instance i, const fmi3Byte b[], size_t n, fmi3FMUState *s)

H_REFUSE(fmi3GetDirectionalDerivative, fmi3Instance i, const fmi3ValueReference u[], size_t nu,
         const fmi3ValueReference k[], size_t nk, const fmi3Float64 seed[], size_t ns, fmi3Float64
         s[], size_t n)
H_REFUSE(fmi3GetAdjointDerivative, fmi3Instance i, const fmi3ValueReference u[], size_t nu, const
         fmi3ValueReference k[], size_t nk, const fmi3Float64 seed[], size_t ns, fmi3Float64 s[],
         size_t n)
H_REFUSE(fmi3EnterConfigurationMode, fmi3Instance i)
H_REFUSE(fmi3ExitConfigurationMode, fmi3Instance i)
H_REFUSE(fmi3GetIntervalDecimal, fmi3Instance i, const fmi3ValueReference vr[], size_t n,
         fmi3Float64 v[], fmi3IntervalQualifier q[])
H_REFUSE(fmi3GetIntervalFraction, fmi3Instance i, const fmi3ValueReference vr[], size_t n,
         fmi3UInt64 c[], fmi3UInt64 r[], fmi3IntervalQualifier q[])
H_REFUSE(fmi3GetShiftDecimal, fmi3Instance i, const fmi3ValueReference vr[], size_t n, fmi3Float64
         v[])
H_REFUSE(fmi3GetShiftFraction, fmi3Instance i, const fmi3ValueReference vr[], size_t n, fmi3UInt64
         c[], fmi3UInt64 r[])
H_REFUSE(fmi3SetIntervalDecimal, fmi3Instance i, const fmi3ValueReference vr[], size_t n, const
         fmi3Float64 v[])
H_REFUSE(fmi3SetIntervalFraction, fmi3Instance i, const fmi3ValueReference vr[], size_t n, const
         fmi3UInt64 c[], const fmi3UInt64 r[])
H_REFUSE(fmi3SetShiftDecimal, fmi3Instance i, const fmi3ValueReference vr[], size_t n, const
         fmi3Float64 v[])
H_REFUSE(fmi3SetShiftFraction, fmi3Instance i, const fmi3ValueReference vr[], size_t n, const
         fmi3UInt64 c[], const fmi3UInt64 r[])
H_REFUSE(fmi3EvaluateDiscreteStates, fmi3Instance i)
H_REFUSE(fmi3UpdateDiscreteStates, fmi3Instance i, fmi3Boolean *a, fmi3Boolean *b, fmi3Boolean *c,
         fmi3Boolean *d, fmi3Boolean *e, fmi3Float64 *f)
H_REFUSE(fmi3EnterContinuousTimeMode, fmi3Instance i)
H_REFUSE(fmi3CompletedIntegratorStep, fmi3Instance i, fmi3Boolean a, fmi3Boolean *b, fmi3Boolean *c)
H_REFUSE(fmi3SetTime, fmi3Instance i, fmi3Float64 t)
H_REFUSE(fmi3SetContinuousStates, fmi3Instance i, const fmi3Float64 x[], size_t n)
H_REFUSE(fmi3GetContinuousStateDerivatives, fmi3Instance i, fmi3Float64 x[], size_t n)
H_REFUSE(fmi3GetEventIndicators, fmi3Instance i, fmi3Float64 x[], size_t n)
H_REFUSE(fmi3GetContinuousStates, fmi3Instance i, fmi3Float64 x[], size_t n)
H_REFUSE(fmi3GetNominalsOfContinuousStates, fmi3Instance i, fmi3Float64 x[], size_t n)
H_REFUSE(fmi3GetNumberOfEventIndicators, fmi3Instance i, size_t *n)
H_REFUSE(fmi3GetNumberOfContinuousStates, fmi3Instance i, size_t *n)
H_REFUSE(fmi3GetOutputDerivatives, fmi3Instance i, const fmi3ValueReference vr[], size_t n, const
         fmi3Int32 o[], fmi3Float64 v[], size_t nv)
H_REFUSE(fmi3ActivateModelPartition, fmi3Instance i, fmi3ValueReference c, fmi3Float64 t)
