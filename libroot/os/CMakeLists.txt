project(libroot_os)

# Guest objects come from the verified export (root CMakeLists.txt).
hyclone_objects_dir(HYCLONE_OBJ_DIR)

include_directories(${CMAKE_SOURCE_DIR}/shared_headers)
include_directories(${CMAKE_SOURCE_DIR}/shared_headers/${HYCLONE_ARCH})

add_library(root_os_system_time OBJECT system_time.cpp)
target_compile_options(root_os_system_time PRIVATE -fPIC)
target_compile_definitions(root_os_system_time PRIVATE -DHYCLONE_LIBROOT)

add_library(root_os_time OBJECT time.cpp)
target_compile_options(root_os_time PRIVATE -fPIC)
target_compile_definitions(root_os_time PRIVATE -DHYCLONE_LIBROOT)

add_library(root_os_tls OBJECT tls.cpp)
target_compile_options(root_os_tls PRIVATE -fPIC)
target_compile_definitions(root_os_tls PRIVATE -DHYCLONE_LIBROOT)

add_library(root_os_objects OBJECT IMPORTED)

set(root_os_arch_objects)

if(HYCLONE_ARCH STREQUAL "x86_64")
    set(root_os_arch_objects
        # Architecture-specific stuff
        ${HYCLONE_OBJ_DIR}/arch/${HYCLONE_ARCH}/byteorder.o
        ${HYCLONE_OBJ_DIR}/arch/${HYCLONE_ARCH}/get_stack_frame.o
        ${HYCLONE_OBJ_DIR}/arch/${HYCLONE_ARCH}/system_info.o
        #${HYCLONE_OBJ_DIR}/arch/${HYCLONE_ARCH}/system_time.o
        #${HYCLONE_OBJ_DIR}/arch/${HYCLONE_ARCH}/thread.o
        #${HYCLONE_OBJ_DIR}/arch/${HYCLONE_ARCH}/time.o
        #${HYCLONE_OBJ_DIR}/arch/${HYCLONE_ARCH}/tls.o

        # sources from generic
		${HYCLONE_OBJ_DIR}/arch/${HYCLONE_ARCH}/generic_atomic.o
		${HYCLONE_OBJ_DIR}/arch/${HYCLONE_ARCH}/generic_stack_trace.o)
endif()

set_property(TARGET root_os_objects PROPERTY
    IMPORTED_OBJECTS
        ${HYCLONE_OBJ_DIR}/Architecture.o
        ${HYCLONE_OBJ_DIR}/area.o
        ${HYCLONE_OBJ_DIR}/atomic.o
        ${HYCLONE_OBJ_DIR}/debug.o
        ${HYCLONE_OBJ_DIR}/driver_settings.o
        ${HYCLONE_OBJ_DIR}/extended_system_info.o
        ${HYCLONE_OBJ_DIR}/find_directory.o
        ${HYCLONE_OBJ_DIR}/find_paths.o
        ${HYCLONE_OBJ_DIR}/fs_attr.o
        ${HYCLONE_OBJ_DIR}/fs_index.o
        ${HYCLONE_OBJ_DIR}/fs_info.o
        ${HYCLONE_OBJ_DIR}/fs_query.o
        ${HYCLONE_OBJ_DIR}/fs_volume.o
        ${HYCLONE_OBJ_DIR}/image.o
        ${HYCLONE_OBJ_DIR}/launch.o
        ${HYCLONE_OBJ_DIR}/memory.o
        ${HYCLONE_OBJ_DIR}/parsedate.o
        ${HYCLONE_OBJ_DIR}/port.o
        ${HYCLONE_OBJ_DIR}/scheduler.o
        ${HYCLONE_OBJ_DIR}/sem.o
        ${HYCLONE_OBJ_DIR}/stack_protector.o
        ${HYCLONE_OBJ_DIR}/system_info.o
        ${HYCLONE_OBJ_DIR}/system_revision.o
        ${HYCLONE_OBJ_DIR}/team.o
        ${HYCLONE_OBJ_DIR}/thread.o
        ${HYCLONE_OBJ_DIR}/time.o
        # Do NOT add this one.
        # syscalls.o
        ${HYCLONE_OBJ_DIR}/wait_for_objects.o

        ${HYCLONE_OBJ_DIR}/init_once.o
        ${HYCLONE_OBJ_DIR}/mutex.o
        ${HYCLONE_OBJ_DIR}/recursive_lock.o
        ${HYCLONE_OBJ_DIR}/rw_lock.o

        ${HYCLONE_OBJ_DIR}/KMessage.o

        ${root_os_arch_objects}
        )

add_library(root_os STATIC blank.c)
add_dependencies(root_os CopyHaikuObjects)
target_link_libraries(root_os PRIVATE root_os_objects)
target_link_libraries(root_os PRIVATE root_os_system_time)
target_link_libraries(root_os PRIVATE root_os_time)
target_link_libraries(root_os PRIVATE root_os_tls)
target_compile_options(root_os PRIVATE -fPIC)