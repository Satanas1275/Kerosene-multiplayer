// Synthetic Windows regression for the local wardrobe reader. No game or ViceHook required.
// From the repo root in an x64 Developer Command Prompt with a target directory:
// cl /nologo /std:c++17 /O2 /MD /W4 /Fo:target/regions.obj /Fe:target/regions.exe tests/wardrobe_regions.cpp && target\regions.exe
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <cstdio>
#include <cstdint>
#include <cstring>

static unsigned queries = 0;
static SIZE_T countQuery(LPCVOID addr, PMEMORY_BASIC_INFORMATION info, SIZE_T len) {
    ++queries;
    return VirtualQuery(addr, info, len);
}
#define VirtualQuery countQuery
#include "../native/metaped.cpp"
#undef VirtualQuery

static unsigned checks = 0;
#define CHECK(expr) do { ++checks; if (!(expr)) { std::fprintf(stderr, "Failure at line %d: %s\n", __LINE__, #expr); return 1; } } while (0)

template<typename T>
static void put(uintptr_t location, T value) {
    std::memcpy(reinterpret_cast<void *>(location), &value, sizeof value);
}

int main() {
    SYSTEM_INFO sys{};
    GetSystemInfo(&sys);
    const uintptr_t pg = sys.dwPageSize;
    CHECK(pg == 4096);
    auto *mem = static_cast<unsigned char *>(VirtualAlloc(nullptr, pg * 10, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE));
    CHECK(mem != nullptr);
    const uintptr_t start = reinterpret_cast<uintptr_t>(mem);
    DWORD prior{};
    CHECK(VirtualProtect(mem + pg * 3, pg, PAGE_NOACCESS, &prior));
    {
        ReadRegions seen{};
        CHECK(readable(start, pg * 3, &seen));
        const auto calls = queries;
        CHECK(readable(start + pg / 2, pg * 2, &seen));
        CHECK(queries == calls);
        CHECK(readable(start + pg * 3 - 1, 1, &seen));
        CHECK(!readable(start + pg * 3 - 1, 2, &seen));
        CHECK(!readable(start + pg * 3, 1, &seen));
        CHECK(!readable(start + pg * 3 - 1, 2));
        CHECK(readable(start + pg * 4, 1, &seen));
        CHECK(!readable(0, 1, &seen));
        CHECK(!readable(UINT64_MAX - 1, 4, &seen));
    }
    // Page 2 was ordinary memory in the first read. Change protection between reads only.
    CHECK(VirtualProtect(mem + pg * 2, pg, PAGE_NOACCESS, &prior));
    {
        ReadRegions fresh{};
        CHECK(!readable(start + pg * 2, 1, &fresh));
        CHECK(!readable(start + pg * 2 - 8, 16, &fresh));
        CHECK(readable(start + pg * 2 - 8, 8, &fresh));
    }
    CHECK(VirtualProtect(mem + pg * 2, pg * 2, PAGE_READWRITE, &prior));
    const uintptr_t meta = start;
    const uintptr_t entries = start + pg;
    const uintptr_t defs = start + pg * 3;
    const uintptr_t records = start + pg * 7;
    constexpr uint32_t N = 73;
    constexpr uint32_t marker = 0xFF001010;
    constexpr uint32_t firstItem = 901;
    constexpr uint32_t firstCat = 7001;
    constexpr uint64_t pack = uint64_t(13) << 32;
    put(meta + kCountOff, N);
    for (uint32_t i = 0; i < N; ++i) {
        const uintptr_t entry = entries + kEntrySize * i;
        const uintptr_t def = defs + i * 128;
        const uintptr_t record = records + i * 64;
        const uintptr_t key = record + (i % 9) * 4;
        if (i % 3 == 0) put(meta + kBlocksOff + (i / 3) * 8, entry);
        put(entry, def);
        put(entry + kRecordOff, record);
        put(def + kItemOff, firstItem + i);
        put(def + kCatOff, firstCat + i);
        put(key, pack | (firstItem + i));
        put(key + 8, marker);
    }
    Worn pieces[N]{};
    CHECK(guardedWorn(meta, pieces, N - 1) == -1);
    queries = 0;
    CHECK(guardedWorn(meta, pieces, N) == N);
    const unsigned firstRead = queries;
    for (uint32_t i = 0; i < N; ++i) {
        CHECK(pieces[i].item == firstItem + i && pieces[i].cat == firstCat + i);
        CHECK(pieces[i].def == defs + 128 * i);
        CHECK(pieces[i].keyAt == int((i % 9) * 4));
        CHECK(pieces[i].key.lo == (pack | (firstItem + i)));
        CHECK(pieces[i].key.hi == marker && pieces[i].key.gender == 1);
    }
    // A second snapshot must see new content, reject inaccessible definitions, and
    // retain the item when its optional record is invalid. Never reuse a previous key.
    put(records + 8, uint32_t(0));
    put(defs + kCatOff, uint32_t(409));
    queries = 0;
    CHECK(guardedWorn(meta, pieces, N) == N);
    CHECK(pieces[0].item == firstItem && pieces[0].cat == 409 && pieces[0].keyAt == -1);
    CHECK(pieces[0].key.lo == 0 && pieces[0].key.hi == 0);
    const unsigned secondRead = queries;
    CHECK(firstRead > 0 && firstRead < N && secondRead > 0 && secondRead < N);
    CHECK(VirtualProtect(mem + pg * 3, pg, PAGE_NOACCESS, &prior));
    CHECK(guardedWorn(meta, pieces, N) == -1);
    CHECK(VirtualProtect(mem + pg * 3, pg, PAGE_READWRITE, &prior));
    CHECK(guardedWorn(meta, pieces, N) == N);
    CHECK(VirtualFree(mem, 0, MEM_RELEASE));
    std::printf("PASS %u checks. Worn components=%u, VirtualQuery calls per synthetic snapshot=%u, %u.\n", checks, N, firstRead, secondRead);
    return 0;
}
