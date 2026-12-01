// include/basalt/spec/corpus_ngram.hpp - read-only mmap'd corpus n-gram table for speculative drafting.
//
// Pre-indexes a tokenized corpus (with -1 sentinels between documents) into two cache-line-aligned
// open-addressing hash tables (trigram + LONG_ORDER-gram), each holding up to WAYS=8 ranked
// candidate end positions with quantized confidence scores. Loaded once per engine process and
// shared read-only across all concurrent slots with zero per-request reset cost.
#pragma once

#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace basalt::spec {

inline uint64_t ngram_mix(uint64_t x) {
    x ^= x >> 33;
    x *= 0xff51afd7ed558ccdull;
    x ^= x >> 33;
    x *= 0xc4ceb9fe1a85ec53ull;
    return x ^ (x >> 33);
}

inline uint64_t ngram_trigram_key(int32_t a, int32_t b, int32_t c) {
    return ngram_mix((uint64_t) (uint32_t) a * 0x9E3779B97F4A7C15ull ^
                     ngram_mix((uint64_t) (uint32_t) b + 0x632BE59BD9B4E019ull) ^
                     ((uint64_t) (uint32_t) c << 1)) |
           1ull;
}

inline uint64_t ngram_long_key(const int32_t* end_ptr, int order) {
    uint64_t h = 0x9E3779B97F4A7C15ull;
    for (int i = 0; i < order; ++i) {
        h = ngram_mix(h ^ (uint64_t) (uint32_t) end_ptr[-i]) + (uint64_t) i;
    }
    return h | 1ull;
}

class CorpusNgramTable {
public:
    static constexpr char kMagic[8] = {'B', 'N', 'G', 'T', 'B', 'L', '0', '1'};
    static constexpr uint32_t kVersion = 1;
    static constexpr int kWays = 8;
    static constexpr int kLongOrder = 8;

    struct alignas(64) Header {
        char magic[8];
        uint32_t version;
        uint32_t min_order;
        uint32_t long_order;
        uint32_t vocab_size;
        uint64_t n_tokens;
        uint64_t short_cap;
        uint64_t long_cap;
        uint64_t tokens_offset;
        uint64_t short_offset;
        uint64_t long_offset;
        uint64_t reserved[7];
    };
    static_assert(sizeof(Header) == 128, "Header must be 128 bytes");

    struct alignas(64) Slot {
        uint64_t key;
        uint32_t pos[kWays];
        uint16_t score[kWays];
        uint8_t n;
        uint8_t pad[7];
    };
    static_assert(sizeof(Slot) == 64, "Slot must be 1 cache line (64 bytes)");

    CorpusNgramTable() = default;
    ~CorpusNgramTable();
    CorpusNgramTable(const CorpusNgramTable&) = delete;
    CorpusNgramTable& operator=(const CorpusNgramTable&) = delete;
    CorpusNgramTable(CorpusNgramTable&& other) noexcept;
    CorpusNgramTable& operator=(CorpusNgramTable&& other) noexcept;

    bool open(const std::string& path, std::string& err);
    void close();
    bool is_open() const { return base_ != nullptr; }

    uint64_t n_tokens() const { return n_tokens_; }
    uint64_t short_cap() const { return short_cap_; }
    uint64_t long_cap() const { return long_cap_; }
    uint32_t vocab_size() const { return vocab_size_; }
    size_t mapped_bytes() const { return mapped_bytes_; }

    /// Query the corpus table for continuations of `hist[0..hist_len-1]`.
    /// When `hint_first >= 0` (e.g., DSpark's top-1 draft token), only continuations starting with
    /// `hint_first` are considered, turning a 1-token neural draft into a multi-token verified span.
    /// Returns number of proposed tokens written to `out` (0 = no suitable match).
    int propose(const int32_t* hist, size_t hist_len, int max_k, int32_t* out, int& out_match,
                int32_t hint_first = -1, int min_match = 3, int max_match = 64,
                uint16_t min_trigram_score = 16384) const;

    /// Build a `.bng` file in C++ (used by unit tests and lightweight CLI tools).
    /// Documents inside `tokens` should be separated by `-1` sentinels.
    static bool build_file(const std::string& path, const std::vector<int32_t>& tokens, uint32_t vocab_size,
                           std::string& err, int min_order = 3);

private:
    const Slot* find_slot(const Slot* table, uint64_t mask, uint64_t key) const;

    void* base_ = nullptr;
    size_t mapped_bytes_ = 0;
    const int32_t* tokens_ = nullptr;
    const Slot* short_ = nullptr;
    const Slot* long_ = nullptr;
    uint64_t n_tokens_ = 0;
    uint64_t short_cap_ = 0;
    uint64_t long_cap_ = 0;
    uint64_t short_mask_ = 0;
    uint64_t long_mask_ = 0;
    uint32_t min_order_ = 3;
    uint32_t long_order_ = kLongOrder;
    uint32_t vocab_size_ = 0;
};

}  // namespace basalt::spec
