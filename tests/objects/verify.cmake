# cmake -DDIR=<export> -DARCH=<arch> [-DEXPECT=<commit>] -P verify.cmake
include(${CMAKE_CURRENT_LIST_DIR}/../../cmake/HyCloneObjects.cmake)
if(NOT DEFINED EXPECT)
    set(EXPECT "")
endif()
hyclone_verify_objects("${DIR}" "${ARCH}" "${EXPECT}")
