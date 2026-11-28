project(libroot_posix)

# Guest objects come from the verified export (root CMakeLists.txt).
hyclone_objects_dir(HYCLONE_OBJ_DIR)

add_subdirectory(signal)
add_subdirectory(stdlib)

set(root_posix_objects
        ${HYCLONE_OBJ_DIR}/posix_arch_${HYCLONE_ARCH}.o
        ${HYCLONE_OBJ_DIR}/posix_crypt.o
        ${HYCLONE_OBJ_DIR}/posix_locale.o
        ${HYCLONE_OBJ_DIR}/posix_main.o
        ${HYCLONE_OBJ_DIR}/posix_pthread.o
        #${HYCLONE_OBJ_DIR}/posix_signal.o
        ${root_posix_signal_objects}
        ${HYCLONE_OBJ_DIR}/posix_stdio.o
        ${HYCLONE_OBJ_DIR}/posix_musl.o
        ${HYCLONE_OBJ_DIR}/posix_gnu_arch_${HYCLONE_ARCH}.o
        ${HYCLONE_OBJ_DIR}/posix_gnu_ext.o
        ${HYCLONE_OBJ_DIR}/posix_gnu_iconv.o
        ${HYCLONE_OBJ_DIR}/posix_gnu_libio.o
        ${HYCLONE_OBJ_DIR}/posix_gnu_regex.o
        ${HYCLONE_OBJ_DIR}/posix_gnu_stdio.o
        ${HYCLONE_OBJ_DIR}/posix_gnu_stdlib.o
        ${HYCLONE_OBJ_DIR}/posix_gnu_wcsmbs.o
        #${HYCLONE_OBJ_DIR}/posix_stdlib.o
        ${root_posix_stdlib_objects}
        ${HYCLONE_OBJ_DIR}/posix_string.o
        ${HYCLONE_OBJ_DIR}/posix_string_arch_${HYCLONE_ARCH}.o
        ${HYCLONE_OBJ_DIR}/posix_sys.o
        ${HYCLONE_OBJ_DIR}/posix_time.o
        ${HYCLONE_OBJ_DIR}/posix_unistd.o
        ${HYCLONE_OBJ_DIR}/posix_wchar.o
        ${HYCLONE_OBJ_DIR}/posix_malloc.o)

add_library(root_posix STATIC ${root_posix_objects})
add_dependencies(root_posix CopyHaikuObjects)
