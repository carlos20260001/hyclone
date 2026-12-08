#include <cassert>
#include <cstring>
#include <fstream>
#include <iostream>
#include <unordered_set>

#include "ksyscalls.h"
#include "haiku_debugger.h"

#define MONIKA_SYSCALL_PREFIX "_moni_"
#define KENREL_SYSCALL_PREFIX "_kern_"

#define STRINGSIZE(x) (sizeof(x) - 1)

std::string GetParameterType(int size)
{
    switch (size)
    {
        case 0:
            return "void";
        case 1:
            return "uint8_t";
        case 2:
            return "uint16_t";
        case 4:
            return "uint32_t";
        case 8:
            return "uint64_t";
        default:
            assert(!"Unsupported size");
    }
}

// Syscalls that must not return when missing: the caller cannot continue.
static bool IsFatalWhenMissing(const char* name)
{
    static const char* const kFatal[] = {
        // Returning instead of restoring the interrupted context would resume
        // the program on the signal handler's stack.
        "_kern_restore_signal_frame",
    };
    for (const char* fatal : kFatal)
    {
        if (strcmp(name, fatal) == 0)
        {
            return true;
        }
    }
    return false;
}

int main(int argc, char** argv)
{
    if (argc != 3 && argc != 4)
    {
        std::cout << "Usage: " << argv[0] << " <path to monika_implemented.txt> <path to output file>"
                  << " [<path to syscall table output>]" << std::endl;
        return 1;
    }

    // Every syscall of the system's table with its argument count, for the
    // argument-count check (tests/guest/check_arity.py).
    if (argc == 4)
    {
        std::ofstream table(argv[3]);
        for (int i = 0; i < kSyscallCount; i++)
        {
            table << std::string(kExtendedSyscallInfos[i].name).substr(STRINGSIZE(KENREL_SYSCALL_PREFIX))
                  << " " << kExtendedSyscallInfos[i].parameter_count << "\n";
        }
    }

    std::ifstream monika_implemented(argv[1]);
    std::ofstream output(argv[2]);

    output << "#include <cstdint>\n\n";
    output << "#include \"extended_commpage.h\"\n\n";
    output << "#include \"export.h\"\n\n";
    output << "#include \"haiku_errors.h\"\n";
    output << "extern \"C\"\n{\n\n";

    output << "void syscall_dispatcher(uint32_t callIndex, void* args, uint64_t* _returnValue);\n\n";

    std::unordered_set<std::string> implemented_syscalls;
    std::string line;
    while (std::getline(monika_implemented, line))
    {
        implemented_syscalls.insert(KENREL_SYSCALL_PREFIX + line.substr(STRINGSIZE(MONIKA_SYSCALL_PREFIX)));
    }

    for (int i = 0; i < kSyscallCount; i++)
    {
        bool implemented = implemented_syscalls.contains(kExtendedSyscallInfos[i].name);

        if (implemented)
        {
            output << "extern ";
        }

        output << GetParameterType(kExtendedSyscallInfos[i].return_type.size)
                  << " "
                  << MONIKA_SYSCALL_PREFIX + std::string(kExtendedSyscallInfos[i].name).substr(STRINGSIZE(KENREL_SYSCALL_PREFIX))
                  << "(";

        for (int j = 0; j < kExtendedSyscallInfos[i].parameter_count; ++j)
        {
            output << GetParameterType(kExtendedSyscallInfos[i].parameters[j].size);

            if (j < kExtendedSyscallInfos[i].parameter_count - 1)
            {
                output << ", ";
            }
        }

        output << ")";

        if (implemented)
        {
            output << ";\n";
        }
        else if (IsFatalWhenMissing(kExtendedSyscallInfos[i].name))
        {
            // Continuing after these would leave the program in a broken
            // state, so a missing one still ends it.
            output << "\n{\n";
            output << "    GET_HOSTCALLS()->printf(\"fatal stub: " << kExtendedSyscallInfos[i].name << "\\n\");\n";
            output << "    GET_SERVERCALLS()->debug_output(\"fatal stub: " << kExtendedSyscallInfos[i].name << "\", " << STRINGSIZE("fatal stub: ") + strlen(kExtendedSyscallInfos[i].name) << ");\n";
            output << "    while (true) { GET_HOSTCALLS()->at_exit(1); }\n";
            output << "}\n";
        }
        else
        {
            // Any other missing syscall fails with ENOSYS, which programs can
            // handle, and says so once (docs/goals/specs/S1-enosys-and-arity.md).
            const std::string message = std::string("hyclone: unimplemented syscall ") + kExtendedSyscallInfos[i].name;
            const std::string returnType = GetParameterType(kExtendedSyscallInfos[i].return_type.size);
            output << "\n{\n";
            output << "    static volatile int reported = 0;\n";
            output << "    if (!reported)\n";
            output << "    {\n";
            output << "        reported = 1;\n";
            output << "        GET_HOSTCALLS()->printf(\"" << message << "\\n\");\n";
            output << "        GET_SERVERCALLS()->debug_output(\"" << message << "\", " << message.size() << ");\n";
            output << "    }\n";
            if (returnType == "void")
            {
                output << "    return;\n";
            }
            else
            {
                output << "    return (" << returnType << ")(int64_t)HAIKU_POSIX_ENOSYS;\n";
            }
            output << "}\n";
        }
    }

    for (int i = 0; i < kSyscallCount; i++)
    {
        output << GetParameterType(kExtendedSyscallInfos[i].return_type.size)
                  << " MONIKA_EXPORT "
                  << kExtendedSyscallInfos[i].name
                  << "(";

        for (int j = 0; j < kExtendedSyscallInfos[i].parameter_count; ++j)
        {
            output << GetParameterType(kExtendedSyscallInfos[i].parameters[j].size);
            output << " ";
            output << "arg" << j;

            if (j < kExtendedSyscallInfos[i].parameter_count - 1)
            {
                output << ", ";
            }
        }

        output << ")\n";
        output << "{\n";
        output << "    uint8_t args[" << sizeof(debug_pre_syscall::args) << "];\n";
        for (int j = 0; j < kExtendedSyscallInfos[i].parameter_count; ++j)
        {
            output << "    *((" << GetParameterType(kExtendedSyscallInfos[i].parameters[j].used_size) << "*)(args + " << kExtendedSyscallInfos[i].parameters[j].offset << ")) = arg" << j << ";\n";
        }
        output << "    uint64_t returnValue;\n";
        output << "    syscall_dispatcher(" << i << ", args, &returnValue);\n";
        if (kExtendedSyscallInfos[i].return_type.size != 0)
        {
            output << "    return (" << GetParameterType(kExtendedSyscallInfos[i].return_type.size) << ")returnValue;\n";
        }
        else
        {
            output << "    return;\n";
        }
        output << "}\n";
    }

    output << "void syscall_dispatcher(uint32_t callIndex, void* args, uint64_t* _returnValue)\n";
    output << "{\n";
    output << "    GET_HOSTCALLS()->debugger_pre_syscall(callIndex, args);\n";
    output << "    switch (callIndex)\n";
    output << "    {\n";
    for (int i = 0; i < kSyscallCount; i++)
    {
        auto name = MONIKA_SYSCALL_PREFIX + std::string(kExtendedSyscallInfos[i].name).substr(STRINGSIZE(KENREL_SYSCALL_PREFIX));
        output << "        case " << i << ":\n";
        if (kExtendedSyscallInfos[i].return_type.size == 0)
        {
            output << "            " << name << "(";
        }
        else
        {
            output << "            *_returnValue = " << name << "(";
        }
        for (int j = 0; j < kExtendedSyscallInfos[i].parameter_count; ++j)
        {
            output << "(" << GetParameterType(kExtendedSyscallInfos[i].parameters[j].size)
                   << ")*((" << GetParameterType(kExtendedSyscallInfos[i].parameters[j].used_size)
                   << "*)((uint8_t*)args + " << kExtendedSyscallInfos[i].parameters[j].offset << "))";
            if (j < kExtendedSyscallInfos[i].parameter_count - 1)
            {
                output << ", ";
            }
        }
        output << ");\n";
        output << "        break;\n";
    }
    output << "        default:\n";
    output << "            *_returnValue = B_BAD_VALUE;\n";
    output << "        break;\n";
    output << "    }\n";
    output << "    GET_HOSTCALLS()->debugger_post_syscall(callIndex, args, *_returnValue);\n";
    output << "}\n";

    output << "\n}\n";

    // The foreign syscalls.o object seems to register weird atexit hooks.
    output.flush();
    _Exit(0);
}
