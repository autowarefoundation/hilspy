#pragma once
#include <stddef.h>
#define RAND_MAX 2147483647
#define EXIT_SUCCESS 0
#define EXIT_FAILURE 1
void *calloc(size_t, size_t);
void free(void *);
void *malloc(size_t);
void *realloc(void *, size_t);
void abort(void);
void exit(int);
int abs(int);
long labs(long);
long long llabs(long long);
int atoi(const char *);
double atof(const char *);
double strtod(const char *, char **);
long strtol(const char *, char **, int);
int rand(void);
void srand(unsigned);
void qsort(void *, size_t, size_t, int (*)(const void *, const void *));
