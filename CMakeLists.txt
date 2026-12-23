cmake_minimum_required(VERSION 3.24)
project(HyClone)

# OFF builds only the host side (hyclone_server, libhpkg and the tests), which
# needs no Haiku objects. Used for the security tests.
option(HYCLONE_BUILD_GUEST "Build the parts that need Haiku build objects" ON)

# The guest side links objects from a system build. They come from an export
# directory made by tools/airos-objects/export-objects.sh, checked against its
# MANIFEST. The build never fetches, builds or copies the system tree itself,
# and never writes into this source tree.
set(HYCLONE_HAIKU_OBJECTS "" CACHE PATH "Export directory with the guest objects (see tools/airos-objects)")
# Optional: the system commit the export must have been built from, so that the
# objects always match the system packages in the prefix.
set(HYCLONE_EXPECTED_SOURCE_COMMIT "" CACHE STRING "Required source commit of the guest objects")

# Kept as an empty target: several subdirectories depend on it by name.
add_custom_target(CopyHaikuObjects)

# hyclone_objects_dir(<var>): the export directory matching the calling
# CMakeLists.txt, for example <export>/libroot/os for libroot/os.
function(hyclone_objects_dir var)
    file(RELATIVE_PATH rel "${CMAKE_SOURCE_DIR}" "${CMAKE_CURRENT_SOURCE_DIR}")
    set(${var} "${HYCLONE_HAIKU_OBJECTS}/${rel}" PARENT_SCOPE)
endfunction()

if(NOT DEFINED HYCLONE_ARCH)
    set(HYCLONE_ARCH "${CMAKE_SYSTEM_PROCESSOR}")
    if(HYCLONE_ARCH MATCHES "aarch64")
        set(HYCLONE_ARCH "arm64")
    endif()
endif()

add_compile_definitions(HYCLONE_ARCH=${HYCLONE_ARCH})

if(HYCLONE_BUILD_GUEST)
    if(HYCLONE_HAIKU_OBJECTS STREQUAL "")
        message(FATAL_ERROR
            "HYCLONE_HAIKU_OBJECTS is not set. Build and export the guest objects with "
            "tools/airos-objects/build-objects.sh, then pass -DHYCLONE_HAIKU_OBJECTS=<export dir>. "
            "Use -DHYCLONE_BUILD_GUEST=OFF to build only the host side.")
    endif()
    get_filename_component(HYCLONE_HAIKU_OBJECTS "${HYCLONE_HAIKU_OBJECTS}" ABSOLUTE)
    include(${CMAKE_CURRENT_SOURCE_DIR}/cmake/HyCloneObjects.cmake)
    hyclone_verify_objects("${HYCLONE_HAIKU_OBJECTS}" "${HYCLONE_ARCH}" "${HYCLONE_EXPECTED_SOURCE_COMMIT}")
endif()


if(NOT DEFINED HYCLONE_HOST)
    set(HYCLONE_HOST "${CMAKE_SYSTEM_NAME}")
    add_compile_definitions(HYCLONE_HOST=${HYCLONE_HOST})
endif()

if(CMAKE_SYSTEM_NAME MATCHES "Linux")
    set(HYCLONE_HOST_LINUX true)
    add_compile_definitions(HYCLONE_HOST_LINUX)
endif()

if(CMAKE_SIZEOF_VOID_P EQUAL 8)
    add_compile_definitions(HAIKU_HOST_PLATFORM_64_BIT)
endif()

# The C++ server reads packages with the Rust reader (crates/hpkg) through
# crates/hyclone-server-ffi instead of libhpkg's parser (docs/rust/
# ARCHITECTURE.md §9, phase R1). Cargo builds the static library offline from
# the vendored crates; this only drives it, as Koan's smithay-koan does.
# On by default since 2026-12-23; OFF keeps libhpkg's parser.
option(HYCLONE_RUST_HPKG "Read packages with the Rust reader" ON)
if(HYCLONE_RUST_HPKG)
    find_program(HYCLONE_CARGO cargo REQUIRED)
    if(CMAKE_BUILD_TYPE STREQUAL "Debug")
        set(_ffi_profile dev)
        set(_ffi_dir debug)
    else()
        set(_ffi_profile release)
        set(_ffi_dir release)
    endif()
    set(_ffi_target "${CMAKE_CURRENT_BINARY_DIR}/cargo-ffi-target")
    set(_ffi_lib "${_ffi_target}/${_ffi_dir}/libhyclone_server_ffi.a")
    add_custom_target(hyclone_server_ffi_cargo
        COMMAND ${CMAKE_COMMAND} -E env
            "CARGO_HOME=${CMAKE_CURRENT_BINARY_DIR}/cargo-home"
            "CARGO_TARGET_DIR=${_ffi_target}"
            ${HYCLONE_CARGO} build --locked --offline --profile ${_ffi_profile}
                -p hyclone-server-ffi --lib
        WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}
        BYPRODUCTS "${_ffi_lib}"
        COMMENT "Building the Rust server facade (hyclone-server-ffi)"
        USES_TERMINAL
        VERBATIM)
    add_library(hyclone_server_ffi STATIC IMPORTED GLOBAL)
    set_target_properties(hyclone_server_ffi PROPERTIES
        IMPORTED_LOCATION "${_ffi_lib}"
        INTERFACE_INCLUDE_DIRECTORIES "${CMAKE_CURRENT_SOURCE_DIR}/crates/hyclone-server-ffi/include"
        INTERFACE_LINK_LIBRARIES "pthread;dl;m;rt;util")
    add_dependencies(hyclone_server_ffi hyclone_server_ffi_cargo)
endif()

# The Rust server (crates/hyclone-server, docs/rust/ARCHITECTURE.md §24)
# installed as bin/hyclone_server in place of the C++ one. The C++ server is
# still built either way (and tested as security_cxx); OFF installs it.
# On by default since 2026-12-23.
option(HYCLONE_RUST_SERVER "Install the Rust server as hyclone_server" ON)
if(HYCLONE_RUST_SERVER)
    find_program(HYCLONE_CARGO cargo REQUIRED)
    if(CMAKE_BUILD_TYPE STREQUAL "Debug")
        set(_server_profile dev)
        set(_server_dir debug)
    else()
        set(_server_profile release)
        set(_server_dir release)
    endif()
    set(_server_target "${CMAKE_CURRENT_BINARY_DIR}/cargo-server-target")
    set(HYCLONE_RUST_SERVER_BINARY "${_server_target}/${_server_dir}/hyclone_server")
    add_custom_target(hyclone_server_rust ALL
        COMMAND ${CMAKE_COMMAND} -E env
            "CARGO_HOME=${CMAKE_CURRENT_BINARY_DIR}/cargo-home"
            "CARGO_TARGET_DIR=${_server_target}"
            ${HYCLONE_CARGO} build --locked --offline --profile ${_server_profile}
                -p hyclone-server --bin hyclone_server
        WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}
        BYPRODUCTS "${HYCLONE_RUST_SERVER_BINARY}"
        COMMENT "Building the Rust server (hyclone-server)"
        USES_TERMINAL
        VERBATIM)
endif()

# The Rust loader (crates/haiku-loader, docs/rust/LOADER.md) installed as
# bin/haiku_loader in place of the C++ one, as HYCLONE_RUST_SERVER does for
# the server. On by default; -DHYCLONE_RUST_LOADER=OFF installs the C++
# loader instead, which is still built either way. Guest builds only.
option(HYCLONE_RUST_LOADER "Install the Rust loader as haiku_loader" ON)
if(HYCLONE_RUST_LOADER AND HYCLONE_BUILD_GUEST)
    find_program(HYCLONE_CARGO cargo REQUIRED)
    if(CMAKE_BUILD_TYPE STREQUAL "Debug")
        set(_loader_profile dev)
        set(_loader_dir debug)
    else()
        set(_loader_profile release)
        set(_loader_dir release)
    endif()
    set(_loader_target "${CMAKE_CURRENT_BINARY_DIR}/cargo-loader-target")
    set(HYCLONE_RUST_LOADER_BINARY "${_loader_target}/${_loader_dir}/haiku_loader")
    add_custom_target(haiku_loader_rust ALL
        COMMAND ${CMAKE_COMMAND} -E env
            "CARGO_HOME=${CMAKE_CURRENT_BINARY_DIR}/cargo-home"
            "CARGO_TARGET_DIR=${_loader_target}"
            ${HYCLONE_CARGO} build --locked --offline --profile ${_loader_profile}
                -p haiku-loader --bin haiku_loader
        WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}
        BYPRODUCTS "${HYCLONE_RUST_LOADER_BINARY}"
        COMMENT "Building the Rust loader (haiku-loader)"
        USES_TERMINAL
        VERBATIM)
endif()

if(HYCLONE_BUILD_GUEST)
    add_subdirectory(monika)
    add_subdirectory(libroot)
    add_subdirectory(runtime_loader)
endif()
add_subdirectory(libhpkg)
add_subdirectory(hpkgvfs_analyze)
if(HYCLONE_BUILD_GUEST)
    add_subdirectory(haiku_loader)
endif()
add_subdirectory(hyclone_server)

# Hardening for the host-side programs (fork fix F6). monika, the guest
# libraries and haiku_loader keep their own flags: they run before or beside the
# guest's TLS setup, where the stack protector cannot work.
function(hyclone_harden target)
    set_property(TARGET ${target} PROPERTY POSITION_INDEPENDENT_CODE ON)
    target_compile_options(${target} PRIVATE
        -fstack-protector-strong
        -fstack-clash-protection
        $<$<NOT:$<CONFIG:Debug>>:-U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=3>)
    get_target_property(type ${target} TYPE)
    if(type STREQUAL "EXECUTABLE")
        target_link_options(${target} PRIVATE -pie -Wl,-z,relro,-z,now)
    endif()
endfunction()

foreach(target hyclone_server hpkg hpkgvfs hpkgvfs_analyze)
    if(TARGET ${target})
        hyclone_harden(${target})
    endif()
endforeach()

if(HYCLONE_HOST_LINUX)
    enable_testing()
    add_subdirectory(tests/security)
    find_package(Python3 COMPONENTS Interpreter)
    if(Python3_FOUND)
        add_test(NAME rootfs
            COMMAND ${Python3_EXECUTABLE} -I ${CMAKE_CURRENT_SOURCE_DIR}/tests/rootfs/test_rootfs.py
                ${CMAKE_CURRENT_SOURCE_DIR}/tools/hyclone-rootfs)
    endif()
    add_test(NAME objects_manifest
        COMMAND sh ${CMAKE_CURRENT_SOURCE_DIR}/tests/objects/test_verify_objects.sh)
    if(HYCLONE_BUILD_GUEST AND Python3_FOUND)
        # Every syscall monika implements takes the arguments the system
        # passes (docs/goals/specs/S1-enosys-and-arity.md).
        add_test(NAME syscall_arity
            COMMAND ${Python3_EXECUTABLE} -I ${CMAKE_CURRENT_SOURCE_DIR}/tests/guest/check_arity.py
                ${CMAKE_CURRENT_BINARY_DIR}/monika/dispatcher/syscall_table.txt
                ${CMAKE_CURRENT_SOURCE_DIR}/monika/dispatcher/arity-exceptions.txt
                ${CMAKE_CURRENT_SOURCE_DIR}/monika/linux)
    endif()
endif()

# The Rust workspace (docs/rust/ARCHITECTURE.md). Phase R0 has no program that
# uses it yet, so it is opt-in: ON builds the workspace and adds its tests to
# ctest. Cargo works offline from the vendored crates, with CARGO_HOME and the
# target directory inside this build tree, as Koan's smithay-koan does.
option(HYCLONE_BUILD_RUST "Build and test the Rust workspace" OFF)
if(HYCLONE_BUILD_RUST)
    find_program(HYCLONE_CARGO cargo REQUIRED)
    if(CMAKE_BUILD_TYPE STREQUAL "Debug")
        set(HYCLONE_CARGO_PROFILE dev)
    else()
        set(HYCLONE_CARGO_PROFILE release)
    endif()
    set(HYCLONE_CARGO_ENV
        "CARGO_HOME=${CMAKE_CURRENT_BINARY_DIR}/cargo-home"
        "CARGO_TARGET_DIR=${CMAKE_CURRENT_BINARY_DIR}/cargo-target")

    add_custom_target(hyclone_rust ALL
        COMMAND ${CMAKE_COMMAND} -E env ${HYCLONE_CARGO_ENV}
            ${HYCLONE_CARGO} build --workspace --locked --offline
                --profile ${HYCLONE_CARGO_PROFILE}
        WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}
        COMMENT "Building the Rust workspace"
        USES_TERMINAL
        VERBATIM)

    if(HYCLONE_HOST_LINUX)
        add_test(NAME rust
            COMMAND ${CMAKE_COMMAND} -E env ${HYCLONE_CARGO_ENV}
                ${HYCLONE_CARGO} test --workspace --locked --offline
            WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR})
        # The phase 1 security suite, unchanged, against the Rust server.
        if(HYCLONE_CARGO_PROFILE STREQUAL "dev")
            set(_rust_server_dir debug)
        else()
            set(_rust_server_dir release)
        endif()
        add_test(NAME security_rust
            COMMAND sh ${CMAKE_CURRENT_SOURCE_DIR}/tests/security/run_security_tests.sh
                ${CMAKE_CURRENT_BINARY_DIR}/cargo-target/${_rust_server_dir}/hyclone_server
                $<TARGET_FILE:peer_auth_test>)
    endif()
endif()
