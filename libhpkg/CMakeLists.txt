project(libhpkg)

include_directories(include)
include_directories(external)

file(GLOB_RECURSE libhpkg_sources ${CMAKE_CURRENT_SOURCE_DIR}/src/*.cpp)
# Exactly one HpkgFileExtractor: the C++ parser, or the Rust reader through
# crates/hyclone-server-ffi (HYCLONE_RUST_HPKG, root CMakeLists.txt).
if(HYCLONE_RUST_HPKG)
    list(REMOVE_ITEM libhpkg_sources ${CMAKE_CURRENT_SOURCE_DIR}/src/HpkgFileExtractor.cpp)
else()
    list(REMOVE_ITEM libhpkg_sources ${CMAKE_CURRENT_SOURCE_DIR}/src/HpkgFileExtractorRust.cpp)
endif()

find_package(ZLIB REQUIRED)

find_path(GMP_INCLUDE_DIR REQUIRED NAMES gmp.h gmpxx.h)
find_library(GMP_LIBRARY REQUIRED NAMES libgmp.a libgmp.lib gmp libgmp)
find_library(ZLIB_LIBRARY REQURIED NAMES libz.a libz.lib zlib zlib)
find_library(ZSTD_LIBRARY REQURIED NAMES libzstd.a libzstd.lib zstd zstd)

include_directories(${GMP_INCLUDE_DIR})

add_library(hpkg STATIC ${libhpkg_sources})
target_link_libraries(hpkg PRIVATE ${ZLIB_LIBRARY})
target_link_libraries(hpkg PRIVATE ${ZSTD_LIBRARY})
target_link_libraries(hpkg PRIVATE ${GMP_LIBRARY})

set_property(TARGET hpkg PROPERTY CXX_STANDARD 20)

if(HYCLONE_RUST_HPKG)
    # PUBLIC: HpkgFileExtractor.h has a member only in this configuration.
    target_compile_definitions(hpkg PUBLIC HYCLONE_RUST_HPKG)
    target_link_libraries(hpkg PUBLIC hyclone_server_ffi)
endif()

add_subdirectory(tests)