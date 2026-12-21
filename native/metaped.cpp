// Adapted from Kerosene src/metaped.cpp (MIT, see LICENSE-Kerosene).
// Script fiber only. Resolve handles anew, never retain a ped pointer across frames.
// No network-provided address, asset key or native code is used directly.
#define WIN32_LEAN_AND_MEAN
#include <iterator>
#include <stdint.h>
#include <windows.h>

namespace {
struct Named {
    uint32_t hash;
    const char *name;
};
// Clothing that covers the body: only taken off a ped that has both base layers under it.
const Named kCovering[] = {
    // underwear and swimwear (0.9.2: off too, as before; the two body layers stay)
    {0x768BC00Au, "undies"},        {0x3E3E663Eu, "altundies"},       {0xC78A7E1Bu, "proxyundies"},
    {0xA997270Cu, "bras"},          {0x05028601u, "altbras"},         {0xF8B760F6u, "proxybras"},
    {0xB26E035Du, "lingerie"},      {0x156C4292u, "altlingerie"},     {0x8BE5B104u, "proxylingerie"},
    {0x1FA32872u, "swimsuit"},      {0x12E116B2u, "altswimsuit"},     {0xDBF778A1u, "proxyswimsuit"},
    {0x1B3E549Cu, "shirts"},        {0xD0C4E8D3u, "altshirts"},       {0xC4F25EB5u, "proxyshirts"},
    {0xB7174333u, "tshirts"},       {0x2530336Du, "alttshirts"},      {0x1D36A415u, "proxytshirts"},
    {0x3F50F104u, "tanktops"},      {0xCDC8E407u, "alttanktops"},     {0xC18815D6u, "proxytanktops"},
    {0x690FFEE0u, "sweatshirts"},   {0x2CAA4535u, "altsweatshirts"},  {0x332E92D8u, "proxysweatshirts"},
    {0x70D4BE6Au, "hoodies"},       {0x0818A780u, "althoodies"},      {0x7C3C43E7u, "proxyhoodies"},
    {0xB82D0DBAu, "jackets"},       {0xAD664D61u, "altjackets"},      {0x53D302D9u, "proxyjackets"},
    {0xE06D30CEu, "coats"},         {0xECE2D351u, "altcoats"},        {0x9DEBFCC2u, "proxycoats"},
    {0x485EE834u, "vests"},         {0x52B16A2Eu, "altvests"},        {0x995B4F19u, "proxyvests"},
    {0xAC641C9Au, "gilets"},        {0x69BE105Fu, "altgilets"},       {0x58FED40Cu, "proxygilets"},
    {0xE067789Fu, "dress"},         {0xF6DA9DB6u, "altdress"},        {0x98647411u, "proxydress"},
    {0x596DBAB8u, "costume"},       {0xF6D4976Du, "cycling"},         {0x1D4C528Au, "pants"},
    {0xC9A23663u, "altpants"},      {0xAED56539u, "proxypants"},      {0x917311A8u, "shorts"},
    {0x49C12CE0u, "altshorts"},     {0xF5D208E9u, "proxyshorts"},     {0xA0E3AB7Fu, "skirts"},
    {0xDAB87ACEu, "altskirts"},     {0xFC364CF7u, "proxyskirts"},     {0xD7C6BADDu, "shoes"},
    {0xC694E875u, "altshoes"},      {0xF861E7CAu, "proxyshoes"},      {0x777EC6EFu, "boots"},
    {0x2393DFC8u, "altboots"},      {0xABDEF141u, "proxyboots"},      {0x7B420F92u, "socks"},
    {0x0F8C1911u, "altsocks"},      {0x6034E61Eu, "proxysocks"},      {0xEABE0032u, "gloves"},
    {0xBF41715Du, "altgloves"},     {0x8947A41Cu, "proxygloves"},     {0xF8BB65BEu, "armortorso"},
    {0xD61925EEu, "altarmortorso"}, {0x67C09EC8u, "proxyarmortorso"}, {0x23858DCEu, "armorarm"},
    {0xDF42DDF8u, "altarmorarm"},   {0x12805080u, "proxyarmorarm"},   {0x8E88BCDEu, "armorleg"},
    {0xF31023B4u, "altarmorleg"},   {0xD8814344u, "proxyarmorleg"},
};
// Accessories: on and over the clothes (hats, glasses, jewellery, bags, holsters...); safe on any ped.
const Named kAccessories[] = {
    {0x9925C067u, "hats"},
    {0x1D79B81Cu, "althats"},
    {0xF9C3EB12u, "proxyhats"},
    {0x119F1244u, "helmets"},
    {0xFC12C26Eu, "althelmets"},
    {0x6AA98185u, "proxyhelmets"},
    {0x7505EF42u, "masks"},
    {0xAD29236Eu, "altmasks"},
    {0xD06BD5B2u, "proxymasks"},
    {0xD49A5421u, "shades"},
    {0xBE054C73u, "altshades"},
    {0x1C1DD8CEu, "proxyshades"},
    {0x7A4CDFC3u, "goggles"},
    {0xBD36AE49u, "altgoggles"},
    {0x3599A872u, "proxygoggles"},
    {0xBCC9A791u, "headphones"},
    {0xC721C2ABu, "altheadphones"},
    {0x29972BF5u, "proxyheadphones"},
    {0xCDD4AEB5u, "haircaps"},
    {0x1B59D99Eu, "althaircaps"},
    {0x589AD0AEu, "proxyhaircaps"},
    {0x83258230u, "hairaccessories"},
    {0x515C25F5u, "althairaccessories"},
    {0xD252B18Fu, "proxyhairaccessories"},
    {0xB8F8D0AEu, "bandanas"},
    {0x2406AF37u, "altbandanas"},
    {0x5519B61Au, "proxybandanas"},
    {0x5FC29285u, "neckwear"},
    {0xFE75E818u, "altneckwear"},
    {0xE55253E8u, "proxyneckwear"},
    {0x284F1925u, "necklaces"},
    {0xC9789984u, "altnecklaces"},
    {0x357638EAu, "proxynecklaces"},
    {0x7939AA29u, "rings"},
    {0x804BC50Du, "altrings"},
    {0x7B434C9Au, "proxyrings"},
    {0xE42FA6F7u, "bracelets"},
    {0x7FE84E9Eu, "watches"},
    {0xFA35111Fu, "altwatches"},
    {0x5B72184Au, "proxywatches"},
    {0x1B2AE76Cu, "piercings"},
    {0x0F334493u, "altpiercings"},
    {0x4835F342u, "proxypiercings"},
    {0x3F7F3587u, "badges"},
    {0x35BC0933u, "altbadges"},
    {0x3ABFC3EEu, "proxybadges"},
    {0xF833735Au, "pins"},
    {0xF463F569u, "altpins"},
    {0x3620668Eu, "proxypins"},
    {0x5374A87Eu, "patches"},
    {0x98C1C4CEu, "altpatches"},
    {0xAE0CADF3u, "proxypatches"},
    {0x2BBA24D3u, "beltbuckles"},
    {0x71C2EC23u, "altbeltbuckles"},
    {0x041E206Du, "proxybeltbuckles"},
    {0x877A2CF7u, "suspenders"},
    {0x81332D8Cu, "altsuspenders"},
    {0x507C807Du, "proxysuspenders"},
    {0x76F0E272u, "aprons"},
    {0x35C97FE3u, "altaprons"},
    {0x1D59E7C9u, "proxyaprons"},
    {0x9BD332FBu, "holstersshoulder"},
    {0x2BEF17A5u, "altholstersshoulder"},
    {0x3EFBF17Au, "proxyholstersshoulder"},
    {0xE193801Eu, "holstersleg"},
    {0xF6C29CF8u, "altholstersleg"},
    {0x423D8367u, "proxyholstersleg"},
    {0xECA1A362u, "holstersarm"},
    {0x95C392B3u, "altholstersarm"},
    {0x813B3D06u, "proxyholstersarm"},
    {0xA0D27180u, "backpacks"},
    {0x874E227Fu, "altbackpacks"},
    {0x1C25FCFFu, "proxybackpacks"},
    {0x8D150D40u, "handbags"},
    {0xB699A081u, "althandbags"},
    {0x5FA93914u, "proxyhandbags"},
    {0xB57E3AA1u, "dufflebags"},
    {0x9B20585Au, "altdufflebags"},
    {0x6A3525F3u, "proxydufflebags"},
    {0xBC87A0F7u, "slings"},
    {0xF8F6EA7Du, "altslings"},
    {0xB6AA477Fu, "proxyslings"},
    {0x36F78B53u, "bagstraps"},
    {0x198C9A6Eu, "altbagstraps"},
    {0xBB96160Du, "proxybagstraps"},
    {0x1ED4D745u, "parachutes"},
    {0x75060BEDu, "altparachutes"},
    {0x9899D996u, "proxyparachutes"},
    {0xA478703Eu, "lights"},
    {0x6D7004FEu, "altlights"},
    {0x3E433B5Fu, "proxylights"},
    {0xEF9F3DC2u, "wings"},
    {0x46B0D46Fu, "altwings"},
    {0x25EDE02Au, "proxywings"},
    {0xBF718B3Au, "wraps"},
    {0xD2F55047u, "altwraps"},
    {0x398A31B5u, "proxywraps"},
};
// Hair and beards: listed in Wearing Now (a catalog hairstyle replaces them), never taken off by Take Off
// Everything.
const Named kHair[] = {
    {0x864B03AEu, "hair"},  {0x7C3689DCu, "althair"},  {0xDCEE8C18u, "proxyhair"},
    {0x44D2709Fu, "beard"}, {0xB84DB493u, "altbeard"}, {0x85DC8364u, "proxybeard"},
};

const Named *find(const Named *b, const Named *e, uint32_t h) {
    for (const Named *p = b; p != e; ++p)
        if (p->hash == h)
            return p;
    return nullptr;
}
bool covering(uint32_t h) { return find(std::begin(kCovering), std::end(kCovering), h) != nullptr; }
bool accessory(uint32_t h) { return find(std::begin(kAccessories), std::end(kAccessories), h) != nullptr; }
constexpr uint32_t kImageSize = 0x0B06D000u;
constexpr uint64_t kResolveRva = 0x0526E340, kMetaRva = 0x00FE83B0;
const uint8_t kResolveSig[] = {0x56, 0x48, 0x83, 0xEC, 0x20, 0xE8};
// One piece onto any ped (0.10.0): see the top of the file.
constexpr uint64_t kKeyRva = 0x01A67930, kResidentRva = 0x019E4DD0, kRequestRva = 0x007A0E80;
constexpr uint32_t kModelInfoOff = 0x20, kGenderOff = 0x264, kGenderOther = 0xF6A70676u;
constexpr uint32_t kItemOff = 0x50, kRecordOff = 0x08, kRecordScan = 0x20;
const uint8_t kKeySig[] = {0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x44, 0x89, 0xC0, 0x44,
                           0x89, 0xC5, 0x89, 0x11, 0x44, 0x89, 0x49, 0x04, 0x66, 0xC7, 0x41, 0x09};
const uint8_t kResidentSig[] = {0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0x48, 0x8D,
                                0x7C, 0x24, 0x20, 0x48, 0x89, 0xF9, 0x48, 0x89, 0xF2, 0xE8};
const uint8_t kRequestSig[] = {0x56, 0x57, 0x48, 0x83, 0xEC, 0x78, 0x4C, 0x89, 0xC8, 0x4C,
                               0x8B, 0x8C, 0x24, 0xB8, 0x00, 0x00, 0x00, 0x48, 0x89, 0xCF,
                               0x48, 0x8B, 0x8C, 0x24, 0xB0, 0x00, 0x00, 0x00};
const uint8_t kMetaSig[] = {0x89, 0xC8, 0x25, 0x00, 0x00, 0x3E, 0x00, 0x3D, 0x00, 0x00, 0x06, 0x00};
constexpr uint32_t kEcsOff = 0x9C, kCountOff = 0x160, kBlocksOff = 0x168, kEntrySize = 0x28, kCatOff = 0x54;
constexpr uint32_t kMaxComponents = 512;
using ResolveFn = uint64_t(__fastcall *)(const void *);
using MetaFn = uint64_t(__fastcall *)(uint32_t);
struct Delegate {
    const void *ctx;
    uint64_t invoke, copy, destroy;
};
static_assert(sizeof(Delegate) == 32, "the game copies a delegate as 32 bytes");
using KeyFn = uint8_t *(__fastcall *)(uint8_t *, uint32_t, uint32_t, uint32_t);
using ResidentFn = uint8_t(__fastcall *)(const uint8_t *);
using RequestFn = void *(__fastcall *)(uint8_t *, const uint8_t *, uint32_t, const float *, const Delegate *,
                                       const Delegate *);
uint64_t g_base = 0;
bool g_faulted = false; // a fault switches it off for the session
// Kerosene's MetaPed reader also reuses VirtualQuery results. Keep these
// ranges on the stack for just one guarded component walk. Never reuse a
// permission check across frames, game calls, characters or outfit changes.
struct ReadRegions {
    struct Range {
        uint64_t begin, end;
    };
    Range ranges[48];
    size_t count;

    bool contains(uint64_t page) const {
        for (size_t i = 0; i < count; ++i)
            if (ranges[i].begin <= page && page < ranges[i].end)
                return true;
        return false;
    }

    void remember(const MEMORY_BASIC_INFORMATION &mi) {
        // If full, fall back to checking the remaining pages as usual.
        if (count < std::size(ranges)) {
            const auto begin = reinterpret_cast<uint64_t>(mi.BaseAddress);
            ranges[count++] = {begin, begin + mi.RegionSize};
        }
    }
};

bool readable(uint64_t p, size_t n, ReadRegions *seen = nullptr) {
    if (p < 0x10000 || p + n < p)
        return false;
    MEMORY_BASIC_INFORMATION mi;
    for (uint64_t q = p & ~0xFFFull; q < p + n; q += 0x1000) {
        if (seen && seen->contains(q))
            continue;
        if (!VirtualQuery(reinterpret_cast<void *>(q), &mi, sizeof(mi)) || mi.State != MEM_COMMIT ||
            (mi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) || !(mi.Protect & 0xEE))
            return false;
        if (seen)
            seen->remember(mi);
    }
    return true;
}
bool same(uint64_t rva, const uint8_t *sig, size_t n) {
    return readable(g_base + rva, n) && memcmp(reinterpret_cast<const void *>(g_base + rva), sig, n) == 0;
}

bool supported(uint64_t base) {
    if (!base || g_faulted)
        return false;
    if (g_base)
        return g_base == base;
    if (!readable(base, 0x400))
        return false;
    const auto pe = *reinterpret_cast<const uint32_t *>(base + 0x3c);
    if (pe < 0x40 || pe > 0x1000 || !readable(base + pe, 0x60))
        return false;
    const auto hdr = reinterpret_cast<const IMAGE_NT_HEADERS64 *>(base + pe);
    if (hdr->FileHeader.TimeDateStamp != 1794606036u || hdr->OptionalHeader.SizeOfImage != kImageSize)
        return false;
    g_base = base;
    if (!same(kResolveRva, kResolveSig, sizeof kResolveSig) || !same(kMetaRva, kMetaSig, sizeof kMetaSig) ||
        !same(kKeyRva, kKeySig, sizeof kKeySig) || !same(kResidentRva, kResidentSig, sizeof kResidentSig) ||
        !same(kRequestRva, kRequestSig, sizeof kRequestSig))
        g_faulted = true;
    return !g_faulted;
}
struct PieceKey {
    uint64_t lo;
    uint32_t hi;
    int gender;
};
struct Worn {
    uint32_t item, cat;
    uint64_t def;
    PieceKey key;
    int keyAt = -1;
};
uint64_t guardedResolve(uint64_t a, uint64_t b) {
    alignas(16) uint64_t ref[2] = {a, b};
    __try {
        return reinterpret_cast<ResolveFn>(g_base + kResolveRva)(ref);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        g_faulted = true;
        return 0;
    }
}
uint64_t guardedMeta(uint32_t ecs) {
    __try {
        return reinterpret_cast<MetaFn>(g_base + kMetaRva)(ecs);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        g_faulted = true;
        return 0;
    }
}
int guardedWorn(uint64_t meta, Worn *out, uint32_t max) {
    ReadRegions seen{};
    __try {
        if (!readable(meta + kCountOff, 8, &seen))
            return -1;
        const uint32_t count = *reinterpret_cast<const uint32_t *>(meta + kCountOff);
        if (count > kMaxComponents || count > max)
            return -1;
        for (uint32_t i = 0; i < count; ++i) {
            const uint64_t blockAt = meta + kBlocksOff + uint64_t(i / 3) * 8;
            if (!readable(blockAt, 8, &seen))
                return -1;
            const uint64_t entry =
                *reinterpret_cast<const uint64_t *>(blockAt) + uint64_t(i % 3) * kEntrySize;
            if (!readable(entry, 16, &seen))
                return -1;
            const uint64_t def = *reinterpret_cast<const uint64_t *>(entry);
            if (!readable(def + kItemOff, 8, &seen))
                return -1;
            Worn &w = out[i];
            w = Worn{};
            w.def = def;
            w.item = *reinterpret_cast<const uint32_t *>(def + kItemOff);
            w.cat = *reinterpret_cast<const uint32_t *>(def + kCatOff);
            const uint64_t rec = *reinterpret_cast<const uint64_t *>(entry + kRecordOff);
            if (!w.item || !readable(rec, kRecordScan + 12, &seen))
                continue;
            for (uint32_t o = 0; o <= kRecordScan;
                 o += 4) { // the key, checked: its item, and the 0xFF that ends every key
                const uint8_t *k = reinterpret_cast<const uint8_t *>(rec + o);
                uint32_t item = 0;
                memcpy(&item, k, 4);
                if (item != w.item || k[11] != 0xFF)
                    continue;
                memcpy(&w.key.lo, k, 8);
                memcpy(&w.key.hi, k + 8, 4);
                w.key.gender = k[8] >> 4;
                w.keyAt = int(o);
                break;
            }
        }
        return int(count);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return -1;
    }
}
// The game's item key for this ped's body: 1 built, 0 the model has no gender field, -1 a fault.
int guardedKey(uint64_t ped, uint32_t item, uint32_t pack, uint8_t *key, uint32_t *gender) {
    __try {
        if (!readable(ped + kModelInfoOff, 8))
            return 0;
        const uint64_t mi = *reinterpret_cast<const uint64_t *>(ped + kModelInfoOff);
        if (!readable(mi + kGenderOff, 4))
            return 0;
        const uint32_t h = *reinterpret_cast<const uint32_t *>(mi + kGenderOff);
        *gender = h != 0 && h != kGenderOther ? 1u : 0u;
        reinterpret_cast<KeyFn>(g_base + kKeyRva)(key, item, *gender, pack);
        key[10] = 0x0F; // every LOD (0x02F800E0 does the same)
        return 1;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        g_faulted = true;
        return -1;
    }
}
int guardedResident(const uint8_t *key) {
    __try {
        return reinterpret_cast<ResidentFn>(g_base + kResidentRva)(key) ? 1 : 0;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        g_faulted = true;
        return -1;
    }
}
// 1 the game took the request, 0 it didn't (its invalid key came back), -1 a fault.
int guardedRequest(const uint8_t *key) {
    alignas(16) uint8_t out[16] = {};
    alignas(16) float pos[4] = {}; // the game reads it with an aligned load (nvianin: vmovaps at 0x00B46DFC)
    alignas(16) Delegate none[2] = {};
    __try {
        reinterpret_cast<RequestFn>(g_base + kRequestRva)(out, key, 0, pos, &none[0], &none[1]);
        return memcmp(out, key, 12) == 0 ? 1 : 0;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        g_faulted = true;
        return -1;
    }
}

bool hair(uint32_t c) { return find(std::begin(kHair), std::end(kHair), c) != nullptr; }
} // namespace

extern "C" int km_worn(uint64_t base, uint64_t a, uint64_t b, uint64_t *items, uint32_t *removable, int cap) {
    __try {
        if (!supported(base))
            return -2;
        const auto ped = guardedResolve(a, b);
        if (!ped || !readable(ped + kEcsOff, 4))
            return -1;
        const auto ecs = *reinterpret_cast<const uint32_t *>(ped + kEcsOff);
        const auto meta = ecs ? guardedMeta(ecs) : 0;
        if (!meta)
            return -1;
        static Worn entries[kMaxComponents];
        const int n = guardedWorn(meta, entries, kMaxComponents);
        if (n <= 0)
            return -1;
        bool top = false, bottom = false, upper = false, lower = false;
        for (int i = 0; i < n; ++i) {
            const auto c = entries[i].cat;
            top |= c == 0x34596CE1u;
            bottom |= c == 0x4E347DC1u;
            upper |= c == 0x3817131Du;
            lower |= c == 0x44925BFDu;
        }
        const bool layered = (top && bottom) || (upper && lower);
        int len = 0;
        for (int i = 0; i < n; ++i) {
            const auto &w = entries[i];
            if (!w.item || !(covering(w.cat) || accessory(w.cat) || hair(w.cat)))
                continue;
            int j = 0;
            while (j < len && uint32_t(items[j]) != w.item)
                ++j;
            if (j == cap)
                return -1; // Never publish a truncated outfit.
            if (j == len) {
                items[j] = w.item;
                // Only remove coverings from a model with a body underneath.
                removable[j] = accessory(w.cat) ? 1 : (layered && covering(w.cat) ? 2 : 0);
                ++len;
            }
            if (w.keyAt >= 0)
                items[j] = w.key.lo;
        }
        return len;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        g_faulted = true;
        return -2;
    }
}

// Rebuild the key locally for this body. Request asynchronously without a callback.
// Return 1 only when the game can equip it now, 0 while streaming, -1 if unavailable.
extern "C" int km_prepare(uint64_t a, uint64_t b, uint64_t piece, uint64_t *lo, uint32_t *hi) {
    if (!g_base || g_faulted || !uint32_t(piece))
        return -1;
    const auto ped = guardedResolve(a, b);
    if (!ped)
        return -1;
    alignas(16) uint8_t key[16] = {};
    uint32_t gender = 0;
    if (guardedKey(ped, uint32_t(piece), uint32_t(piece >> 32), key, &gender) != 1)
        return -1;
    memcpy(lo, key, 8);
    memcpy(hi, key + 8, 4);
    if (uint32_t(*lo) != uint32_t(piece))
        return -1;
    int resident = guardedResident(key);
    if (resident != 0)
        return resident;
    return guardedRequest(key) == 1 ? 0 : -1;
}
