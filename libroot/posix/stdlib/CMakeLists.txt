project(libroot_posix_stdlib)

# Guest objects come from the verified export (root CMakeLists.txt).
hyclone_objects_dir(HYCLONE_OBJ_DIR)

include_directories(${CMAKE_SOURCE_DIR}/shared_headers)
include_directories(${CMAKE_SOURCE_DIR}/shared_headers/${HYCLONE_ARCH})

add_library(root_posix_stdlib_pty OBJECT pty.cpp)
target_compile_options(root_posix_stdlib_pty PRIVATE -fPIC)
target_compile_definitions(root_posix_stdlib_pty PRIVATE -DHYCLONE_LIBROOT)

set(root_posix_stdlib_objects
    ${HYCLONE_OBJ_DIR}/abs.o
    ${HYCLONE_OBJ_DIR}/atfork.o
    ${HYCLONE_OBJ_DIR}/atof.o
    ${HYCLONE_OBJ_DIR}/atoi.o
    ${HYCLONE_OBJ_DIR}/bsearch.o
    ${HYCLONE_OBJ_DIR}/div.o
    ${HYCLONE_OBJ_DIR}/env.o
    ${HYCLONE_OBJ_DIR}/exit.o
    ${HYCLONE_OBJ_DIR}/heapsort.o
    ${HYCLONE_OBJ_DIR}/merge.o
    ${HYCLONE_OBJ_DIR}/mktemp.o
    #${HYCLONE_OBJ_DIR}/pty.o
    ${HYCLONE_OBJ_DIR}/qsort.o
    ${HYCLONE_OBJ_DIR}/qsort_r.o
    ${HYCLONE_OBJ_DIR}/radixsort.o
    ${HYCLONE_OBJ_DIR}/random.o
    ${HYCLONE_OBJ_DIR}/reallocarray.o
    ${HYCLONE_OBJ_DIR}/realpath.o
    ${HYCLONE_OBJ_DIR}/strfmon.o

    $<TARGET_OBJECTS:root_posix_stdlib_pty>

    PARENT_SCOPE)
