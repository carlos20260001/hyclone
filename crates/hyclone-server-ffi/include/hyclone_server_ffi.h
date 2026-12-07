/*
 * The C interface the C++ server uses to call Rust code during the port
 * (docs/rust/ARCHITECTURE.md §4.6, boundary B5 in §5.5). Hand-written: keep
 * it in step with crates/hyclone-server-ffi/src/lib.rs. Removed, with the
 * crate, once the server is Rust.
 *
 * Ownership: hyclone_hpkg_open() returns a handle the caller frees with
 * hyclone_hpkg_close(). Everything a function returns through pointers is
 * owned by the handle and valid until it is closed. Status: 0 on success,
 * -1 on failure, with a NUL-terminated message in the caller's buffer.
 * Handles may be used from several threads; calls on one handle are
 * serialised.
 */
#ifndef HYCLONE_SERVER_FFI_H
#define HYCLONE_SERVER_FFI_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct hyclone_hpkg hyclone_hpkg;

enum hyclone_hpkg_section {
    HYCLONE_HPKG_PACKAGE_ATTRIBUTES = 0,
    HYCLONE_HPKG_TOC = 1,
};

enum hyclone_hpkg_value_kind {
    HYCLONE_HPKG_INT = 0,
    HYCLONE_HPKG_STRING = 1,
    HYCLONE_HPKG_RAW_INLINE = 2,
    HYCLONE_HPKG_RAW_HEAP = 3,
};

/* One attribute of a section, in depth-first order. A child follows its
 * parent with depth + 1. */
typedef struct hyclone_hpkg_attribute {
    uint32_t depth;
    uint8_t id;            /* the format's attribute id */
    uint8_t kind;          /* enum hyclone_hpkg_value_kind */
    uint64_t int_value;    /* HYCLONE_HPKG_INT: unsigned, as libhpkg reads it */
    const uint8_t* bytes;  /* STRING and RAW_INLINE: the bytes (no NUL) */
    size_t length;         /* STRING and RAW_INLINE: their length */
    uint64_t heap_offset;  /* RAW_HEAP: where the bytes are in the heap */
    uint64_t heap_length;  /* RAW_HEAP: how many */
} hyclone_hpkg_attribute;

/* Opens a package and checks its header and string tables. */
int32_t hyclone_hpkg_open(const char* path, hyclone_hpkg** handle,
    char* error, size_t error_size);

void hyclone_hpkg_close(hyclone_hpkg* handle);

/* The attributes of a section. For HYCLONE_HPKG_TOC the TOC's entry names are
 * checked first: a name that could escape its directory fails the call. */
int32_t hyclone_hpkg_attributes(hyclone_hpkg* handle, uint32_t section,
    const hyclone_hpkg_attribute** attributes, size_t* count,
    char* error, size_t error_size);

/* Copies length bytes at offset of the uncompressed heap into buffer, which
 * must hold at least length bytes. */
int32_t hyclone_hpkg_read_heap(hyclone_hpkg* handle, uint64_t offset,
    uint64_t length, uint8_t* buffer, size_t buffer_size,
    char* error, size_t error_size);

/* The uncompressed heap's size. */
uint64_t hyclone_hpkg_heap_size(hyclone_hpkg* handle);

#ifdef __cplusplus
}
#endif

#endif /* HYCLONE_SERVER_FFI_H */
