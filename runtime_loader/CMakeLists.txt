project(runtime_loader)

# Guest objects come from the verified export (root CMakeLists.txt).
hyclone_objects_dir(HYCLONE_OBJ_DIR)

# Imported object library
add_library(HaikuRuntimeLoaderObjects OBJECT IMPORTED)

set_property(TARGET HaikuRuntimeLoaderObjects PROPERTY
    IMPORTED_OBJECTS
        ${HYCLONE_OBJ_DIR}/add_ons.o
        ${HYCLONE_OBJ_DIR}/commpage.o
        ${HYCLONE_OBJ_DIR}/elf.o
        ${HYCLONE_OBJ_DIR}/elf_haiku_version.o
        ${HYCLONE_OBJ_DIR}/elf_load_image.o
        ${HYCLONE_OBJ_DIR}/elf_symbol_lookup.o
        ${HYCLONE_OBJ_DIR}/elf_tls.o
        ${HYCLONE_OBJ_DIR}/elf_versioning.o
        ${HYCLONE_OBJ_DIR}/pe.o
        ${HYCLONE_OBJ_DIR}/errors.o
        ${HYCLONE_OBJ_DIR}/export.o
        ${HYCLONE_OBJ_DIR}/heap.o
        ${HYCLONE_OBJ_DIR}/images.o
        ${HYCLONE_OBJ_DIR}/runtime_loader.o
        ${HYCLONE_OBJ_DIR}/utility.o
)

add_custom_target(RemoveHaikuSyscalls
    DEPENDS ${HYCLONE_OBJ_DIR}/libruntime_loader.a
    COMMAND cp ${HYCLONE_OBJ_DIR}/libruntime_loader.a ${CMAKE_CURRENT_BINARY_DIR}/libruntime_loader_nosyscalls.a
    COMMAND ar d ${CMAKE_CURRENT_BINARY_DIR}/libruntime_loader_nosyscalls.a syscalls.o tls.o)

add_library(runtime_loader SHARED blank.c)
target_link_options(runtime_loader PRIVATE
    -nodefaultlibs
    -nostartfiles
    -Wl,--no-undefined,-shared,-Bsymbolic,-soname=runtime_loader,-entry=runtime_loader
)
set_target_properties(runtime_loader PROPERTIES
    OUTPUT_NAME "runtime_loader"
    SUFFIX ""
    PREFIX "")
add_dependencies(runtime_loader RemoveHaikuSyscalls)
target_link_libraries(runtime_loader PRIVATE HaikuRuntimeLoaderObjects)
target_link_libraries(runtime_loader PRIVATE monika)
target_link_libraries(runtime_loader PRIVATE root_os_tls)
target_link_libraries(runtime_loader PRIVATE ${HYCLONE_OBJ_DIR}/libgcc_eh-kernel.a)
target_link_libraries(runtime_loader PRIVATE ${HYCLONE_OBJ_DIR}/libgcc-kernel.a)
target_link_libraries(runtime_loader PRIVATE ${HYCLONE_OBJ_DIR}/libruntime_loader_${HYCLONE_ARCH}.a)
target_link_libraries(runtime_loader PRIVATE ${CMAKE_CURRENT_BINARY_DIR}/libruntime_loader_nosyscalls.a)

install(TARGETS runtime_loader DESTINATION bin)
