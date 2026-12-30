/* The FMI 3.0 co-simulation interface of a state chart, included by the
 * generated chart.c after `Model`, `variables`, `chart_init` and `chart_run`.
 * Written by hilspy (Apache-2.0). */

static bool h_invalid(const Model *m) { return m == NULL; }

static void h_reset(Model *m) {
    fmi3LogMessageCallback log = m->log;
    void *env = m->env;
    bool events = m->events;
    memset(m, 0, sizeof *m);
    m->log = log;
    m->env = env;
    m->events = events;
    chart_defaults(m);
}

const char *fmi3GetVersion(void) { return fmi3Version; }

/* No category means all of them. */
fmi3Status fmi3SetDebugLogging(fmi3Instance i, fmi3Boolean on, size_t n, const fmi3String c[]) {
    Model *m = (Model *)i;
    if (h_invalid(m)) return fmi3Error;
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
    if (h_invalid(m)) return fmi3Error;
    m->start = start;
    m->time = start;
    return fmi3OK;
}

fmi3Status fmi3ExitInitializationMode(fmi3Instance i) {
    Model *m = (Model *)i;
    if (h_invalid(m)) return fmi3Error;
    chart_init(m);
    return fmi3OK;
}

fmi3Status fmi3EnterEventMode(fmi3Instance i) { (void)i; return fmi3Error; }
fmi3Status fmi3EnterStepMode(fmi3Instance i) { (void)i; return fmi3Error; }
fmi3Status fmi3Terminate(fmi3Instance i) { return h_invalid(i) ? fmi3Error : fmi3OK; }

fmi3Status fmi3Reset(fmi3Instance i) {
    if (h_invalid(i)) return fmi3Error;
    h_reset((Model *)i);
    return fmi3OK;
}

fmi3Status fmi3DoStep(
    fmi3Instance i, fmi3Float64 t, fmi3Float64 h, fmi3Boolean no_rollback,
    fmi3Boolean *event_needed, fmi3Boolean *terminate, fmi3Boolean *early, fmi3Float64 *last) {
    Model *m = (Model *)i;
    (void)no_rollback;
    if (h_invalid(m) || !(h > 0)) return fmi3Error;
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
        if (h_invalid(i) || n != nv) return fmi3Error;                                            \
        for (size_t k = 0; k < n; k++) {                                                          \
            fmi3##T *p = (fmi3##T *)h_find((Model *)i, vr[k], TAG, false);                        \
            if (p == NULL) return fmi3Error;                                                      \
            values[k] = *p;                                                                       \
        }                                                                                         \
        return fmi3OK;                                                                            \
    }                                                                                             \
    fmi3Status fmi3Set##T(fmi3Instance i, const fmi3ValueReference vr[], size_t n,                \
                          const fmi3##T values[], size_t nv) {                                    \
        if (h_invalid(i) || n != nv) return fmi3Error;                                            \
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

fmi3Status fmi3GetNumberOfVariableDependencies(fmi3Instance i, fmi3ValueReference vr, size_t *n) {
    (void)i; (void)vr; (void)n;
    return fmi3Error;
}
fmi3Status fmi3GetVariableDependencies(
    fmi3Instance i, fmi3ValueReference dependent, size_t e1[], fmi3ValueReference independents[],
    size_t e2[], fmi3DependencyKind kinds[], size_t n) {
    (void)i; (void)dependent; (void)e1; (void)independents; (void)e2; (void)kinds; (void)n;
    return fmi3Error;
}

fmi3Status fmi3GetFMUState(fmi3Instance i, fmi3FMUState *state) {
    if (h_invalid(i) || state == NULL) return fmi3Error;
    if (*state == NULL) *state = malloc(sizeof(Model));
    if (*state == NULL) return fmi3Error;
    memcpy(*state, i, sizeof(Model));
    return fmi3OK;
}
fmi3Status fmi3SetFMUState(fmi3Instance i, fmi3FMUState state) {
    Model *m = (Model *)i;
    if (h_invalid(m) || state == NULL) return fmi3Error;
    fmi3LogMessageCallback log = m->log;
    void *env = m->env;
    bool events = m->events;
    memcpy(m, state, sizeof *m);
    m->log = log;
    m->env = env;
    m->events = events;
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
fmi3Status fmi3SerializedFMUStateSize(fmi3Instance i, fmi3FMUState s, size_t *n) {
    (void)i; (void)s; (void)n;
    return fmi3Error;
}
fmi3Status fmi3SerializeFMUState(fmi3Instance i, fmi3FMUState s, fmi3Byte b[], size_t n) {
    (void)i; (void)s; (void)b; (void)n;
    return fmi3Error;
}
fmi3Status fmi3DeserializeFMUState(fmi3Instance i, const fmi3Byte b[], size_t n, fmi3FMUState *s) {
    (void)i; (void)b; (void)n; (void)s;
    return fmi3Error;
}

fmi3Status fmi3GetDirectionalDerivative(
    fmi3Instance i, const fmi3ValueReference u[], size_t nu, const fmi3ValueReference k[],
    size_t nk, const fmi3Float64 seed[], size_t ns, fmi3Float64 s[], size_t n) {
    (void)i; (void)u; (void)nu; (void)k; (void)nk; (void)seed; (void)ns; (void)s; (void)n;
    return fmi3Error;
}
fmi3Status fmi3GetAdjointDerivative(
    fmi3Instance i, const fmi3ValueReference u[], size_t nu, const fmi3ValueReference k[],
    size_t nk, const fmi3Float64 seed[], size_t ns, fmi3Float64 s[], size_t n) {
    (void)i; (void)u; (void)nu; (void)k; (void)nk; (void)seed; (void)ns; (void)s; (void)n;
    return fmi3Error;
}
fmi3Status fmi3EnterConfigurationMode(fmi3Instance i) { (void)i; return fmi3Error; }
fmi3Status fmi3ExitConfigurationMode(fmi3Instance i) { (void)i; return fmi3Error; }
fmi3Status fmi3GetIntervalDecimal(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                                  fmi3Float64 v[], fmi3IntervalQualifier q[]) {
    (void)i; (void)vr; (void)n; (void)v; (void)q;
    return fmi3Error;
}
fmi3Status fmi3GetIntervalFraction(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                                   fmi3UInt64 c[], fmi3UInt64 r[], fmi3IntervalQualifier q[]) {
    (void)i; (void)vr; (void)n; (void)c; (void)r; (void)q;
    return fmi3Error;
}
fmi3Status fmi3GetShiftDecimal(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                               fmi3Float64 v[]) {
    (void)i; (void)vr; (void)n; (void)v;
    return fmi3Error;
}
fmi3Status fmi3GetShiftFraction(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                                fmi3UInt64 c[], fmi3UInt64 r[]) {
    (void)i; (void)vr; (void)n; (void)c; (void)r;
    return fmi3Error;
}
fmi3Status fmi3SetIntervalDecimal(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                                  const fmi3Float64 v[]) {
    (void)i; (void)vr; (void)n; (void)v;
    return fmi3Error;
}
fmi3Status fmi3SetIntervalFraction(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                                   const fmi3UInt64 c[], const fmi3UInt64 r[]) {
    (void)i; (void)vr; (void)n; (void)c; (void)r;
    return fmi3Error;
}
fmi3Status fmi3SetShiftDecimal(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                               const fmi3Float64 v[]) {
    (void)i; (void)vr; (void)n; (void)v;
    return fmi3Error;
}
fmi3Status fmi3SetShiftFraction(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                                const fmi3UInt64 c[], const fmi3UInt64 r[]) {
    (void)i; (void)vr; (void)n; (void)c; (void)r;
    return fmi3Error;
}
fmi3Status fmi3EvaluateDiscreteStates(fmi3Instance i) { (void)i; return fmi3Error; }
fmi3Status fmi3UpdateDiscreteStates(
    fmi3Instance i, fmi3Boolean *a, fmi3Boolean *b, fmi3Boolean *c, fmi3Boolean *d,
    fmi3Boolean *e, fmi3Float64 *f) {
    (void)i; (void)a; (void)b; (void)c; (void)d; (void)e; (void)f;
    return fmi3Error;
}
fmi3Status fmi3EnterContinuousTimeMode(fmi3Instance i) { (void)i; return fmi3Error; }
fmi3Status fmi3CompletedIntegratorStep(fmi3Instance i, fmi3Boolean a, fmi3Boolean *b,
                                       fmi3Boolean *c) {
    (void)i; (void)a; (void)b; (void)c;
    return fmi3Error;
}
fmi3Status fmi3SetTime(fmi3Instance i, fmi3Float64 t) { (void)i; (void)t; return fmi3Error; }
fmi3Status fmi3SetContinuousStates(fmi3Instance i, const fmi3Float64 x[], size_t n) {
    (void)i; (void)x; (void)n;
    return fmi3Error;
}
fmi3Status fmi3GetContinuousStateDerivatives(fmi3Instance i, fmi3Float64 x[], size_t n) {
    (void)i; (void)x; (void)n;
    return fmi3Error;
}
fmi3Status fmi3GetEventIndicators(fmi3Instance i, fmi3Float64 x[], size_t n) {
    (void)i; (void)x; (void)n;
    return fmi3Error;
}
fmi3Status fmi3GetContinuousStates(fmi3Instance i, fmi3Float64 x[], size_t n) {
    (void)i; (void)x; (void)n;
    return fmi3Error;
}
fmi3Status fmi3GetNominalsOfContinuousStates(fmi3Instance i, fmi3Float64 x[], size_t n) {
    (void)i; (void)x; (void)n;
    return fmi3Error;
}
fmi3Status fmi3GetNumberOfEventIndicators(fmi3Instance i, size_t *n) {
    (void)i; (void)n;
    return fmi3Error;
}
fmi3Status fmi3GetNumberOfContinuousStates(fmi3Instance i, size_t *n) {
    (void)i; (void)n;
    return fmi3Error;
}
fmi3Status fmi3GetOutputDerivatives(fmi3Instance i, const fmi3ValueReference vr[], size_t n,
                                    const fmi3Int32 o[], fmi3Float64 v[], size_t nv) {
    (void)i; (void)vr; (void)n; (void)o; (void)v; (void)nv;
    return fmi3Error;
}
fmi3Status fmi3ActivateModelPartition(fmi3Instance i, fmi3ValueReference c, fmi3Float64 t) {
    (void)i; (void)c; (void)t;
    return fmi3Error;
}
