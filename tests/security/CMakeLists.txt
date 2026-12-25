project(hyclone_security_tests)

# Host-side regression tests for the fork's security fixes. They need only
# hyclone_server, so they also build with -DHYCLONE_BUILD_GUEST=OFF.

# The attacker client, in Rust (tests/security/peer-auth-test). It is
# built with its own target directory and imported as the executable
# target peer_auth_test, which the tests below and security_rust name.
find_program(HYCLONE_CARGO cargo REQUIRED)
if(CMAKE_BUILD_TYPE STREQUAL "Debug")
    set(_peer_auth_profile dev)
    set(_peer_auth_dir debug)
else()
    set(_peer_auth_profile release)
    set(_peer_auth_dir release)
endif()
set(_peer_auth_target "${CMAKE_BINARY_DIR}/cargo-security-target")
set(HYCLONE_PEER_AUTH_TEST "${_peer_auth_target}/${_peer_auth_dir}/peer_auth_test")
add_custom_target(peer_auth_test_cargo ALL
    COMMAND ${CMAKE_COMMAND} -E env
        "CARGO_HOME=${CMAKE_BINARY_DIR}/cargo-home"
        "CARGO_TARGET_DIR=${_peer_auth_target}"
        ${HYCLONE_CARGO} build --locked --offline --profile ${_peer_auth_profile}
            -p peer-auth-test --bin peer_auth_test
    WORKING_DIRECTORY ${CMAKE_SOURCE_DIR}
    BYPRODUCTS "${HYCLONE_PEER_AUTH_TEST}"
    COMMENT "Building the security suite's client (peer-auth-test)"
    USES_TERMINAL
    VERBATIM)
add_executable(peer_auth_test IMPORTED GLOBAL)
set_target_properties(peer_auth_test PROPERTIES
    IMPORTED_LOCATION "${HYCLONE_PEER_AUTH_TEST}")
# Whatever depends on peer_auth_test builds the client first.
add_dependencies(peer_auth_test peer_auth_test_cargo)

# "security" tests the server that is installed as hyclone_server; with
# HYCLONE_RUST_SERVER the C++ one, still built, is tested as security_cxx.
if(HYCLONE_RUST_SERVER)
    add_test(NAME security
        COMMAND sh ${CMAKE_CURRENT_SOURCE_DIR}/run_security_tests.sh
            ${HYCLONE_RUST_SERVER_BINARY} $<TARGET_FILE:peer_auth_test>)
    add_test(NAME security_cxx
        COMMAND sh ${CMAKE_CURRENT_SOURCE_DIR}/run_security_tests.sh
            $<TARGET_FILE:hyclone_server> $<TARGET_FILE:peer_auth_test>)
else()
    add_test(NAME security
        COMMAND sh ${CMAKE_CURRENT_SOURCE_DIR}/run_security_tests.sh
            $<TARGET_FILE:hyclone_server> $<TARGET_FILE:peer_auth_test>)
endif()
