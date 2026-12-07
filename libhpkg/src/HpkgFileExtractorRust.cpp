// HpkgFileExtractor on top of the Rust package reader (crates/hpkg, through
// the C interface of crates/hyclone-server-ffi). Built instead of
// HpkgFileExtractor.cpp when HYCLONE_RUST_HPKG is ON
// (docs/rust/ARCHITECTURE.md §9, phase R1).
//
// The Rust reader returns each section as a flat list of attributes in
// depth-first order; this file rebuilds libhpkg's attribute objects from it,
// with strings already resolved and heap data read through a HeapReader that
// calls back into Rust. hpkgvfs and the server see the same objects as before.

#include <cstring>
#include <memory>
#include <string>
#include <vector>

#include <gmpxx.h>

#include <hyclone_server_ffi.h>

#include <libhpkg/AttributeContext.h>
#include <libhpkg/AttributeIterator.h>
#include <libhpkg/Heap/HeapReader.h>
#include <libhpkg/HpkException.h>
#include <libhpkg/HpkgFileExtractor.h>
#include <libhpkg/Model/AttributeId.h>
#include <libhpkg/Model/IntAttribute.h>
#include <libhpkg/Model/RawHeapAttribute.h>
#include <libhpkg/Model/RawInlineAttribute.h>
#include <libhpkg/Model/StringInlineAttribute.h>

namespace LibHpkg
{
    using namespace LibHpkg::Heap;
    using namespace LibHpkg::Model;

    namespace
    {
        constexpr size_t kErrorSize = 512;

        std::shared_ptr<hyclone_hpkg> OpenRust(const std::filesystem::path& file)
        {
            char error[kErrorSize] = {};
            hyclone_hpkg* handle = nullptr;
            if (hyclone_hpkg_open(file.c_str(), &handle, error, sizeof(error)) != 0)
            {
                throw HpkException("unable to open " + file.string() + ": " + error);
            }
            return std::shared_ptr<hyclone_hpkg>(handle, hyclone_hpkg_close);
        }

        // Reads the heap through the Rust reader. Shared with the attribute
        // contexts, which may outlive the extractor.
        class RustHeapReader : public HeapReader
        {
        private:
            std::shared_ptr<hyclone_hpkg> package;

        public:
            explicit RustHeapReader(std::shared_ptr<hyclone_hpkg> package_)
                : package(std::move(package_))
            {
            }

            void ReadHeap(std::vector<uint8_t>& buffer, size_t bufferOffset,
                const HeapCoordinates& coordinates) override
            {
                if (bufferOffset > buffer.size()
                    || coordinates.GetLength() > buffer.size() - bufferOffset)
                {
                    throw HpkException("heap read larger than its buffer");
                }
                char error[kErrorSize] = {};
                if (hyclone_hpkg_read_heap(package.get(), coordinates.GetOffset(),
                        coordinates.GetLength(), buffer.data() + bufferOffset,
                        buffer.size() - bufferOffset, error, sizeof(error)) != 0)
                {
                    throw HpkException(std::string("heap read failed: ") + error);
                }
            }

            int ReadHeap(size_t offset) override
            {
                uint8_t byte = 0;
                char error[kErrorSize] = {};
                if (hyclone_hpkg_read_heap(package.get(), offset, 1, &byte, 1,
                        error, sizeof(error)) != 0)
                {
                    throw HpkException(std::string("heap read failed: ") + error);
                }
                return byte;
            }
        };

        std::shared_ptr<Attribute> MakeAttribute(const hyclone_hpkg_attribute& raw)
        {
            const auto& ids = AttributeId::GetValues();
            if (raw.id >= ids.size())
            {
                throw HpkException("unknown attribute id " + std::to_string(raw.id));
            }
            const AttributeId& id = ids[raw.id];
            switch (raw.kind)
            {
                case HYCLONE_HPKG_INT:
                    return std::make_shared<IntAttribute>(id, mpz_class((unsigned long)raw.int_value));
                case HYCLONE_HPKG_STRING:
                    return std::make_shared<StringInlineAttribute>(id,
                        std::string((const char*)raw.bytes, raw.length));
                case HYCLONE_HPKG_RAW_INLINE:
                    return std::make_shared<RawInlineAttribute>(id,
                        std::vector<uint8_t>(raw.bytes, raw.bytes + raw.length));
                case HYCLONE_HPKG_RAW_HEAP:
                    return std::make_shared<RawHeapAttribute>(id,
                        HeapCoordinates(raw.heap_offset, raw.heap_length));
                default:
                    throw HpkException("unknown attribute kind " + std::to_string(raw.kind));
            }
        }

        std::vector<std::shared_ptr<Attribute>> ReadSection(
            const std::shared_ptr<hyclone_hpkg>& package, uint32_t section)
        {
            const hyclone_hpkg_attribute* list = nullptr;
            size_t count = 0;
            char error[kErrorSize] = {};
            if (hyclone_hpkg_attributes(package.get(), section, &list, &count,
                    error, sizeof(error)) != 0)
            {
                throw HpkException(std::string("invalid package: ") + error);
            }

            // Rebuild the tree: `open[d]` is the attribute at depth d whose
            // children are being read.
            std::vector<std::shared_ptr<Attribute>> roots;
            std::vector<std::shared_ptr<Attribute>> open;
            std::vector<std::vector<std::shared_ptr<Attribute>>> children;
            auto closeTo = [&](size_t depth)
            {
                while (open.size() > depth)
                {
                    open.back()->SetChildAttributes(std::move(children.back()));
                    open.pop_back();
                    children.pop_back();
                }
            };
            for (size_t i = 0; i < count; i++)
            {
                const auto& raw = list[i];
                if (raw.depth > open.size())
                {
                    throw HpkException("attribute list out of order");
                }
                closeTo(raw.depth);
                auto attribute = MakeAttribute(raw);
                (open.empty() ? roots : children.back()).push_back(attribute);
                open.push_back(attribute);
                children.emplace_back();
            }
            closeTo(0);
            return roots;
        }
    }

    HpkgFileExtractor::HpkgFileExtractor(const std::filesystem::path& file_)
        : file(file_), header(), rustPackage(OpenRust(file_))
    {
    }

    std::shared_ptr<AttributeContext> HpkgFileExtractor::GetPackageAttributeContext() const
    {
        auto context = std::make_shared<AttributeContext>();
        context->HeapReader = std::make_shared<RustHeapReader>(rustPackage);
        return context;
    }

    std::shared_ptr<AttributeIterator> HpkgFileExtractor::GetPackageAttributesIterator() const
    {
        throw HpkException("attribute iterators are not available with the Rust reader; use GetPackageAttributes()");
    }

    std::vector<std::shared_ptr<Attribute>> HpkgFileExtractor::GetPackageAttributes() const
    {
        return ReadSection(rustPackage, HYCLONE_HPKG_PACKAGE_ATTRIBUTES);
    }

    std::shared_ptr<AttributeContext> HpkgFileExtractor::GetTocContext() const
    {
        return GetPackageAttributeContext();
    }

    std::shared_ptr<AttributeIterator> HpkgFileExtractor::GetTocIterator() const
    {
        throw HpkException("attribute iterators are not available with the Rust reader; use GetToc()");
    }

    std::vector<std::shared_ptr<Attribute>> HpkgFileExtractor::GetToc() const
    {
        return ReadSection(rustPackage, HYCLONE_HPKG_TOC);
    }

    HpkgHeader HpkgFileExtractor::ReadHeader() const
    {
        HpkgHeader result{};
        result.HeapSizeUncompressed = (long)hyclone_hpkg_heap_size(rustPackage.get());
        return result;
    }
}
