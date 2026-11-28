project(libroot_posix_signal)

# Guest objects come from the verified export (root CMakeLists.txt).
hyclone_objects_dir(HYCLONE_OBJ_DIR)

include_directories(${CMAKE_SOURCE_DIR}/shared_headers)
include_directories(${CMAKE_SOURCE_DIR}/shared_headers/${HYCLONE_ARCH})

add_library(root_posix_signal_signal_limits OBJECT signal_limits.cpp)
target_compile_options(root_posix_signal_signal_limits PRIVATE -fPIC)
target_compile_definitions(root_posix_signal_signal_limits PRIVATE -DHYCLONE_LIBROOT)

set(root_posix_signal_objects
        ${HYCLONE_OBJ_DIR}/kill.o
        ${HYCLONE_OBJ_DIR}/killpg.o
        ${HYCLONE_OBJ_DIR}/psiginfo.o
        ${HYCLONE_OBJ_DIR}/psignal.o
        ${HYCLONE_OBJ_DIR}/raise.o
        ${HYCLONE_OBJ_DIR}/send_signal.o
        ${HYCLONE_OBJ_DIR}/set_signal_mask.o
        ${HYCLONE_OBJ_DIR}/set_signal_stack.o
        ${HYCLONE_OBJ_DIR}/sigaction.o
        ${HYCLONE_OBJ_DIR}/sigaltstack.o
        ${HYCLONE_OBJ_DIR}/sighold.o
        ${HYCLONE_OBJ_DIR}/sigignore.o
        ${HYCLONE_OBJ_DIR}/siginterrupt.o
        ${HYCLONE_OBJ_DIR}/signal.o
        #${HYCLONE_OBJ_DIR}/signal_limits.o
        ${HYCLONE_OBJ_DIR}/sigpause.o
        ${HYCLONE_OBJ_DIR}/sigpending.o
        ${HYCLONE_OBJ_DIR}/sigqueue.o
        ${HYCLONE_OBJ_DIR}/sigrelse.o
        ${HYCLONE_OBJ_DIR}/sigset.o
        ${HYCLONE_OBJ_DIR}/sigset_accessors.o
        ${HYCLONE_OBJ_DIR}/sigsuspend.o
        ${HYCLONE_OBJ_DIR}/sigwait.o
        ${HYCLONE_OBJ_DIR}/sigwaitinfo.o
        ${HYCLONE_OBJ_DIR}/strsignal.o

        $<TARGET_OBJECTS:root_posix_signal_signal_limits>

        PARENT_SCOPE)
