// Prints a package the way the C++ reader (libhpkg) sees it, in the canonical
// form the Rust reader's dumper (crates/hpkg/examples/hpkg-dump.rs) also
// prints, so the two can be compared line by line:
//
//   == attributes | == toc
//   <two spaces per level><id name> int <unsigned decimal>
//   <two spaces per level><id name> str <hex bytes>
//   <two spaces per level><id name> raw <length> <FNV-1a 64 of the bytes, hex>
//
// Raw values are read through the heap, so every chunk they touch is
// decompressed. Usage: hpkg_dump <package.hpkg>
#include <cinttypes>
#include <cstdio>
#include <memory>
#include <string>
#include <vector>

#include <gmpxx.h>

#include <libhpkg/Compat/ByteSource.h>
#include <libhpkg/HpkgFileExtractor.h>
#include <libhpkg/Model/Attribute.h>

using namespace LibHpkg;
using namespace LibHpkg::Model;

static uint64_t Fnv1a(const std::vector<uint8_t>& data)
{
    uint64_t hash = 0xcbf29ce484222325ULL;
    for (uint8_t b : data)
    {
        hash ^= b;
        hash *= 0x100000001b3ULL;
    }
    return hash;
}

static void Dump(const std::vector<std::shared_ptr<Attribute>>& attributes,
    const std::shared_ptr<AttributeContext>& context, int depth)
{
    for (const auto& a : attributes)
    {
        std::printf("%s%s ", std::string(depth * 2, ' ').c_str(), a->GetAttributeId().GetName());
        switch (a->GetAttributeType())
        {
            case AttributeType::INT:
                std::printf("int %s\n", a->GetValue<mpz_class>(context).get_str(10).c_str());
                break;
            case AttributeType::STRING:
            {
                std::string s = a->GetValue<std::string>(context);
                std::printf("str ");
                for (unsigned char c : s)
                    std::printf("%02x", c);
                std::printf("\n");
                break;
            }
            case AttributeType::RAW:
            {
                auto data = a->GetValue<std::shared_ptr<Compat::ByteSource>>(context)->Read();
                std::printf("raw %zu %016" PRIx64 "\n", data.size(), Fnv1a(data));
                break;
            }
            default:
                std::printf("unknown\n");
        }
        Dump(a->GetChildAttributes(), context, depth + 1);
    }
}

int main(int argc, char** argv)
{
    if (argc != 2)
    {
        std::fprintf(stderr, "usage: hpkg_dump <package.hpkg>\n");
        return 2;
    }
    try
    {
        HpkgFileExtractor extractor(argv[1]);
        std::printf("== attributes\n");
        Dump(extractor.GetPackageAttributes(), extractor.GetPackageAttributeContext(), 0);
        std::printf("== toc\n");
        Dump(extractor.GetToc(), extractor.GetTocContext(), 0);
    }
    catch (const std::exception& e)
    {
        std::fprintf(stderr, "hpkg_dump: %s\n", e.what());
        return 1;
    }
    return 0;
}
