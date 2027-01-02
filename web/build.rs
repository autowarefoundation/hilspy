//! What a chart's module, loaded beside the engine (`engine.js`), needs of
//! it: the C library, the stack and the table of functions.

/// Of the C library: what the sources of a chart call, and all of `math.h`
/// and what else a guard or action may use of the headers they include.
const LIBRARY: &str = "
    calloc free malloc realloc abort exit abs labs llabs atoi atof strtod strtol rand srand qsort
    memchr memcmp memcpy memmove memset strcat strchr strcmp strcpy strlen strncat strncmp strncpy
    strrchr strstr fflush fprintf fputc fputs stdout stderr
    printf puts putchar snprintf sprintf sscanf vsnprintf
    acos acosf acosh acoshf asin asinf asinh asinhf atan atanf atan2 atan2f atanh atanhf
    cbrt cbrtf ceil ceilf copysign copysignf cos cosf cosh coshf erf erff erfc erfcf exp expf
    exp2 exp2f expm1 expm1f fabs fabsf fdim fdimf floor floorf fma fmaf fmax fmaxf fmin fminf
    fmod fmodf frexp frexpf hypot hypotf ilogb ilogbf ldexp ldexpf lgamma lgammaf llrint llrintf
    llround llroundf log logf log10 log10f log1p log1pf log2 log2f logb logbf lrint lrintf lround
    lroundf modf modff nan nanf nearbyint nearbyintf nextafter nextafterf pow powf remainder
    remainderf remquo remquof rint rintf round roundf scalbln scalblnf scalbn scalbnf sin sinf
    sinh sinhf sqrt sqrtf tan tanf tanh tanhf tgamma tgammaf trunc truncf
";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for name in LIBRARY.split_whitespace().chain(["__stack_pointer"]) {
        println!("cargo:rustc-link-arg=--export={name}");
    }
    for option in ["--export-table", "--growable-table"] {
        println!("cargo:rustc-link-arg={option}");
    }
    // Code that a fuzzer runs: an overflow traps instead of writing over data.
    println!("cargo:rustc-link-arg=--stack-first");
    println!("cargo:rustc-link-arg=-zstack-size=4194304");
}
