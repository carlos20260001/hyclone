project(libroot)

# Guest objects come from the verified export (root CMakeLists.txt).
hyclone_objects_dir(HYCLONE_OBJ_DIR)

add_subdirectory(posix)
add_subdirectory(os)

add_library(root SHARED ${HYCLONE_OBJ_DIR}/libroot_init.o)
target_link_options(root PRIVATE
    -nodefaultlibs
    -nostartfiles
    # Haiku does not support DT_GNU_HASH
    -Wl,--hash-style=both,--version-script=${CMAKE_CURRENT_SOURCE_DIR}/libroot_versions)
target_link_libraries(root PRIVATE ${HYCLONE_OBJ_DIR}/crti.o)
target_link_libraries(root PRIVATE ${HYCLONE_OBJ_DIR}/crtbeginS.o)
target_link_libraries(root PRIVATE ${HYCLONE_OBJ_DIR}/init_term_dyn.o)
target_link_libraries(root PRIVATE "$<LINK_LIBRARY:WHOLE_ARCHIVE,monika>")
target_link_libraries(root PRIVATE "$<LINK_LIBRARY:WHOLE_ARCHIVE,root_os>")
target_link_libraries(root PRIVATE "$<LINK_LIBRARY:WHOLE_ARCHIVE,root_posix>")
target_link_libraries(root PRIVATE ${HYCLONE_OBJ_DIR}/libsupc++.a)
target_link_libraries(root PRIVATE ${HYCLONE_OBJ_DIR}/libgcc.a)
target_link_libraries(root PRIVATE ${HYCLONE_OBJ_DIR}/libgcc_s.so.1)
target_link_libraries(root PRIVATE ${HYCLONE_OBJ_DIR}/crtendS.o)
target_link_libraries(root PRIVATE ${HYCLONE_OBJ_DIR}/crtn.o)

add_custom_target(SetHyCloneRevision ALL
    DEPENDS root
    COMMAND CMAKE_CURRENT_BINARY_DIR=${CMAKE_CURRENT_BINARY_DIR} ${CMAKE_CURRENT_SOURCE_DIR}/set_hyclone_revision.sh)

install(TARGETS root DESTINATION lib)
install(FILES ${HYCLONE_OBJ_DIR}/libgcc_s.so.1 DESTINATION lib)