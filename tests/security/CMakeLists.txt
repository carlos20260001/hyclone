project(hyclone_security_tests)

# Host-side regression tests for the fork's security fixes. They need only
# hyclone_server, so they also build with -DHYCLONE_BUILD_GUEST=OFF.

add_executable(peer_auth_test peer_auth_test.cpp)
target_include_directories(peer_auth_test PRIVATE
    ${CMAKE_SOURCE_DIR}/shared_headers
    ${CMAKE_SOURCE_DIR}/shared_headers/${HYCLONE_ARCH})
set_property(TARGET peer_auth_test PROPERTY CXX_STANDARD 20)
target_compile_options(peer_auth_test PRIVATE -Wall -Werror)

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
