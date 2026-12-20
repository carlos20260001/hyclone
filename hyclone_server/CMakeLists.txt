project(hyclone_server)

include_directories(${CMAKE_CURRENT_SOURCE_DIR})
include_directories(${CMAKE_SOURCE_DIR}/shared_headers)
include_directories(${CMAKE_SOURCE_DIR}/shared_headers/${HYCLONE_ARCH})
include_directories(${CMAKE_SOURCE_DIR}/hpkgvfs_analyze/include)

string(TOLOWER ${HYCLONE_HOST} host)

file(GLOB_RECURSE SERVER_SYSTEM_SPECIFIC_SOURCES ${CMAKE_CURRENT_SOURCE_DIR}/sys/${host}/*.cpp)

add_executable(hyclone_server
    main.cpp

    area.cpp
    associateddata.cpp
    entry_ref.cpp
    hsemaphore.cpp
    image.cpp
    io_context.cpp
    kmessage.cpp
    port.cpp
    process.cpp
    server_apploadnotification.cpp
    server_debug.cpp
    server_dispatch.cpp
    server_errno.cpp
    server_filesystem.cpp
    server_memory.cpp
    server_messaging.cpp
    server_nodemonitor.cpp
    server_notificationimpl.cpp
    server_notifications.cpp
    server_prefix.cpp
    server_requests.cpp
    server_systemnotification.cpp
    server_usermap.cpp
    server_vfs.cpp
    server_workers.cpp
    shutdown.cpp
    system.cpp
    thread.cpp

    fs/bindfs.cpp
    fs/devfs.cpp
    fs/hostfs.cpp
    fs/packagefs.cpp
    fs/ramfs.cpp
    fs/rootfs.cpp
    fs/systemfs.cpp

    ${SERVER_SYSTEM_SPECIFIC_SOURCES})

set_property(TARGET hyclone_server PROPERTY CXX_STANDARD 20)
target_link_libraries(hyclone_server PRIVATE hpkgvfs)
target_compile_options(hyclone_server PRIVATE
    -Werror -Wall
    -Wno-multichar -Wno-reorder
    -Werror=return-type -Werror=shadow)

if(HYCLONE_USE_SANITIZERS)
    target_compile_options(hyclone_server PRIVATE -fsanitize=address)
    target_link_options(hyclone_server PRIVATE -fsanitize=address)
endif()

if(HYCLONE_HOST_LINUX)
    target_link_libraries(hyclone_server PRIVATE pthread)
endif()

# hyclone_server runs unprivileged, as the user who owns the session. Do not
# give it file capabilities: they apply to every user who runs the binary.
# With HYCLONE_RUST_SERVER the Rust server is installed under the same name.
if(HYCLONE_RUST_SERVER)
    install(PROGRAMS ${HYCLONE_RUST_SERVER_BINARY} DESTINATION bin RENAME hyclone_server)
else()
    install(TARGETS hyclone_server DESTINATION bin)
endif()
