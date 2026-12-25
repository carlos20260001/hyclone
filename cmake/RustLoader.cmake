# The loader (crates/haiku-loader, docs/rust/LOADER.md), installed as
# bin/haiku_loader. Guest builds only: the root CMakeLists.txt includes this
# file when HYCLONE_BUILD_GUEST is ON. Cargo builds it offline from the
# vendored crates, with CARGO_HOME and the target directory inside the build
# tree.

find_program(HYCLONE_CARGO cargo REQUIRED)
if(CMAKE_BUILD_TYPE STREQUAL "Debug")
    set(_loader_profile dev)
    set(_loader_dir debug)
else()
    set(_loader_profile release)
    set(_loader_dir release)
endif()
set(_loader_target "${CMAKE_BINARY_DIR}/cargo-loader-target")
set(HYCLONE_LOADER_BINARY "${_loader_target}/${_loader_dir}/haiku_loader")
add_custom_target(haiku_loader_rust ALL
    COMMAND ${CMAKE_COMMAND} -E env
        "CARGO_HOME=${CMAKE_BINARY_DIR}/cargo-home"
        "CARGO_TARGET_DIR=${_loader_target}"
        ${HYCLONE_CARGO} build --locked --offline --profile ${_loader_profile}
            -p haiku-loader --bin haiku_loader
    WORKING_DIRECTORY ${CMAKE_SOURCE_DIR}
    BYPRODUCTS "${HYCLONE_LOADER_BINARY}"
    COMMENT "Building the loader (haiku-loader)"
    USES_TERMINAL
    VERBATIM)
install(PROGRAMS ${HYCLONE_LOADER_BINARY} DESTINATION bin RENAME haiku_loader)
