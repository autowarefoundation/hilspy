/* The entry of a DLL with nothing to do. */
int _dllstart(void *dll, unsigned reason, void *reserved) {
    (void)dll; (void)reason; (void)reserved;
    return 1;
}
