/* TinyCC in WASI: it ends the program at an error, and runs no other. */
#ifndef HILSPY_WASI_H
#define HILSPY_WASI_H
#include <stdlib.h>
typedef int jmp_buf[1];
#define setjmp(b) ((void)(b), 0)
#define longjmp(b, v) exit(v)
#define _SETJMP_H
#define __wasilibc_setjmp_h
#define execvp(program, arguments) (-1)
#define system(command) (-1)
#endif
