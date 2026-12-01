// src/spec/corpus_ngram.cpp - see include/basalt/spec/corpus_ngram.hpp.
#include "basalt/spec/corpus_ngram.hpp"

#include <algorithm>
#include <cstring>
#include <fstream>
#include <unordered_map>

#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

namespace basalt::spec {

namespace {
bool is_pow2(uint64_t x) { return x > 0 && (x & (x - 1)) == 0; }
uint64_t next_pow2(uint64_t x) {
    uint64_t p = 1;
    while (p < x) p <<= 1;
    return p;
}
}  // namespace

CorpusNgramTable::~CorpusNgramTable() { close(); }

CorpusNgramTable::CorpusNgramTable(CorpusNgramTable&& other) noexcept { *this = std::move(other); }

CorpusNgramTable& CorpusNgramTable::operator=(CorpusNgramTable&& other) noexcept {
    if (this == &other) return *this;
    close();
    base_ = other.base_;
    mapped_bytes_ = other.mapped_bytes_;
    tokens_ = other.tokens_;
    short_ = other.short_;
    long_ = other.long_;
    n_tokens_ = other.n_tokens_;
    short_cap_ = other.short_cap_;
    long_cap_ = other.long_cap_;
    short_mask_ = other.short_mask_;
    long_mask_ = other.long_mask_;
    min_order_ = other.min_order_;
    long_order_ = other.long_order_;
    vocab_size_ = other.vocab_size_;
    other.base_ = nullptr;
    other.mapped_bytes_ = 0;
    other.tokens_ = nullptr;
    other.short_ = nullptr;
    other.long_ = nullptr;
    other.n_tokens_ = 0;
    other.short_cap_ = 0;
    other.long_cap_ = 0;
    other.short_mask_ = 0;
    other.long_mask_ = 0;
    return *this;
}

void CorpusNgramTable::close() {
    if (base_ != nullptr) {
        munmap(base_, mapped_bytes_);
        base_ = nullptr;
    }
    mapped_bytes_ = 0;
    tokens_ = nullptr;
    short_ = nullptr;
    long_ = nullptr;
    n_tokens_ = 0;
    short_cap_ = 0;
    long_cap_ = 0;
    short_mask_ = 0;
    long_mask_ = 0;
}

bool CorpusNgramTable::open(const std::string& path, std::string& err) {
    close();
    const int fd = ::open(path.c_str(), O_RDONLY);
    if (fd < 0) {
        err = "cannot open ngram table: " + path;
        return false;
    }
    struct stat st{};
    if (fstat(fd, &st) != 0 || st.st_size < (off_t) sizeof(Header)) {
        ::close(fd);
        err = "ngram table too small: " + path;
        return false;
    }
    const size_t bytes = (size_t) st.st_size;
    void* mem = mmap(nullptr, bytes, PROT_READ, MAP_PRIVATE, fd, 0);
    ::close(fd);
    if (mem == MAP_FAILED) {
        err = "mmap failed for ngram table: " + path;
        return false;
    }
    const auto* hdr = reinterpret_cast<const Header*>(mem);
    if (std::memcmp(hdr->magic, kMagic, 8) != 0) {
        munmap(mem, bytes);
        err = "bad ngram table magic in " + path;
        return false;
    }
    if (hdr->version != kVersion) {
        munmap(mem, bytes);
        err = "unsupported ngram table version in " + path;
        return false;
    }
    if (!is_pow2(hdr->short_cap) || !is_pow2(hdr->long_cap) || hdr->long_order < 4 || hdr->long_order > 32) {
        munmap(mem, bytes);
        err = "invalid ngram table geometry in " + path;
        return false;
    }
    const uint64_t tok_end = hdr->tokens_offset + hdr->n_tokens * sizeof(int32_t);
    const uint64_t short_end = hdr->short_offset + hdr->short_cap * sizeof(Slot);
    const uint64_t long_end = hdr->long_offset + hdr->long_cap * sizeof(Slot);
    if (hdr->tokens_offset < sizeof(Header) || (hdr->tokens_offset % 4) != 0 || (hdr->short_offset % 64) != 0 ||
        (hdr->long_offset % 64) != 0 || tok_end > bytes || short_end > bytes || long_end > bytes) {
        munmap(mem, bytes);
        err = "ngram table section bounds invalid in " + path;
        return false;
    }
    base_ = mem;
    mapped_bytes_ = bytes;
    const auto* raw = reinterpret_cast<const uint8_t*>(mem);
    tokens_ = reinterpret_cast<const int32_t*>(raw + hdr->tokens_offset);
    short_ = reinterpret_cast<const Slot*>(raw + hdr->short_offset);
    long_ = reinterpret_cast<const Slot*>(raw + hdr->long_offset);
    n_tokens_ = hdr->n_tokens;
    short_cap_ = hdr->short_cap;
    long_cap_ = hdr->long_cap;
    short_mask_ = hdr->short_cap - 1;
    long_mask_ = hdr->long_cap - 1;
    min_order_ = std::max<uint32_t>(3, hdr->min_order);
    long_order_ = hdr->long_order;
    vocab_size_ = hdr->vocab_size;
    return true;
}

const CorpusNgramTable::Slot* CorpusNgramTable::find_slot(const Slot* table, uint64_t mask, uint64_t key) const {
    for (uint64_t i = key & mask, probes = 0; probes <= mask; i = (i + 1) & mask, ++probes) {
        const Slot& s = table[i];
        if (s.key == key) return &s;
        if (s.key == 0) return nullptr;
    }
    return nullptr;
}

int CorpusNgramTable::propose(const int32_t* hist, size_t hist_len, int max_k, int32_t* out, int& out_match,
                              int32_t hint_first, int min_match, int max_match, uint16_t min_trigram_score) const {
    out_match = 0;
    if (!is_open() || hist == nullptr || hist_len < 3 || max_k <= 0 || n_tokens_ < 4) return 0;
    const size_t cur = hist_len - 1;
    if (hist[cur] < 0 || hist[cur - 1] < 0 || hist[cur - 2] < 0) return 0;

    const int eff_min = std::max<int>((int) min_order_, min_match);
    const Slot* slots[2] = {nullptr, nullptr};
    if (hist_len >= (size_t) long_order_) {
        bool clean = true;
        for (uint32_t i = 0; i < long_order_; ++i) {
            if (hist[cur - i] < 0) {
                clean = false;
                break;
            }
        }
        if (clean) slots[0] = find_slot(long_, long_mask_, ngram_long_key(hist + cur, (int) long_order_));
    }
    slots[1] = find_slot(short_, short_mask_, ngram_trigram_key(hist[cur - 2], hist[cur - 1], hist[cur]));

    uint32_t best_pos = 0;
    int best_len = 0;
    uint16_t best_score = 0;
    bool found = false;

    for (const Slot* s : slots) {
        if (s == nullptr) continue;
        const int nw = std::min<int>((int) s->n, kWays);
        for (int w = 0; w < nw; ++w) {
            const uint32_t p = s->pos[w];
            if ((uint64_t) p + 1 >= n_tokens_) continue;
            const int32_t next_tok = tokens_[p + 1];
            if (next_tok < 0) continue;   // document boundary: no continuation
            if (hint_first >= 0 && next_tok != hint_first) continue;

            int len = 0;
            const int lim = (int) std::min<size_t>((size_t) max_match, std::min<size_t>((size_t) p + 1, hist_len));
            while (len < lim) {
                const int32_t ct = tokens_[p - (uint32_t) len];
                const int32_t ht = hist[cur - (size_t) len];
                if (ct < 0 || ct != ht) break;
                ++len;
            }
            if (len < eff_min) continue;
            // For short unguided trigrams, require sufficient corpus purity to avoid noisy guesses.
            const uint16_t sc = s->score[w];
            if (len == 3 && hint_first < 0 && sc < min_trigram_score) continue;

            if (!found || len > best_len || (len == best_len && sc > best_score)) {
                found = true;
                best_pos = p;
                best_len = len;
                best_score = sc;
            }
        }
    }

    if (!found) return 0;
    out_match = best_len;
    int k = 0;
    for (uint64_t q = (uint64_t) best_pos + 1; q < n_tokens_ && k < max_k; ++q) {
        const int32_t tok = tokens_[q];
        if (tok < 0) break;   // stop at document sentinel
        out[k++] = tok;
    }
    return k;
}

bool CorpusNgramTable::build_file(const std::string& path, const std::vector<int32_t>& tokens, uint32_t vocab_size,
                                  std::string& err, int min_order) {
    if (tokens.size() < 4) {
        err = "corpus too small to index";
        return false;
    }
    struct Cand {
        uint32_t pos;
        int32_t next_tok;
        uint32_t count;
    };
    // Group occurrences by key -> map[next_tok] -> (count, representative end pos).
    auto index_order = [&](int order, std::vector<Slot>& out_table) {
        std::unordered_map<uint64_t, std::unordered_map<int32_t, std::pair<uint32_t, uint32_t>>> groups;
        for (size_t end = (size_t) order - 1; end + 1 < tokens.size(); ++end) {
            if (tokens[end + 1] < 0) continue;
            bool clean = true;
            for (int i = 0; i < order; ++i) {
                if (tokens[end - (size_t) i] < 0) {
                    clean = false;
                    break;
                }
            }
            if (!clean) continue;
            const uint64_t key = (order == 3)
                                     ? ngram_trigram_key(tokens[end - 2], tokens[end - 1], tokens[end])
                                     : ngram_long_key(tokens.data() + end, order);
            auto& entry = groups[key][tokens[end + 1]];
            entry.first += 1;
            entry.second = (uint32_t) end;
        }
        const uint64_t cap = std::max<uint64_t>(64, next_pow2(std::max<size_t>(1, groups.size()) * 2));
        const uint64_t mask = cap - 1;
        out_table.assign((size_t) cap, Slot{});
        for (const auto& [key, next_map] : groups) {
            uint64_t total = 0;
            std::vector<Cand> cands;
            cands.reserve(next_map.size());
            for (const auto& [nt, cp] : next_map) {
                total += cp.first;
                cands.push_back(Cand{cp.second, nt, cp.first});
            }
            std::sort(cands.begin(), cands.end(), [](const Cand& a, const Cand& b) {
                if (a.count != b.count) return a.count > b.count;
                return a.pos > b.pos;
            });
            uint64_t idx = key & mask;
            while (out_table[idx].key != 0) idx = (idx + 1) & mask;
            Slot& s = out_table[idx];
            s.key = key;
            const int nw = std::min<int>((int) cands.size(), kWays);
            s.n = (uint8_t) nw;
            for (int w = 0; w < nw; ++w) {
                s.pos[w] = cands[(size_t) w].pos;
                const double purity = total > 0 ? (double) cands[(size_t) w].count / (double) total : 0.0;
                const uint32_t q = (uint32_t) std::clamp(purity * 65535.0 + 0.5, 1.0, 65535.0);
                s.score[w] = (uint16_t) q;
            }
        }
    };

    std::vector<Slot> short_tbl, long_tbl;
    index_order(3, short_tbl);
    index_order(kLongOrder, long_tbl);

    auto align64 = [](uint64_t x) { return (x + 63ull) & ~63ull; };
    Header hdr{};
    std::memcpy(hdr.magic, kMagic, 8);
    hdr.version = kVersion;
    hdr.min_order = (uint32_t) std::max(3, min_order);
    hdr.long_order = kLongOrder;
    hdr.vocab_size = vocab_size;
    hdr.n_tokens = tokens.size();
    hdr.short_cap = short_tbl.size();
    hdr.long_cap = long_tbl.size();
    hdr.tokens_offset = sizeof(Header);
    hdr.short_offset = align64(hdr.tokens_offset + hdr.n_tokens * sizeof(int32_t));
    hdr.long_offset = align64(hdr.short_offset + hdr.short_cap * sizeof(Slot));

    std::ofstream out(path, std::ios::binary | std::ios::trunc);
    if (!out) {
        err = "cannot create ngram table file: " + path;
        return false;
    }
    out.write(reinterpret_cast<const char*>(&hdr), sizeof(hdr));
    out.write(reinterpret_cast<const char*>(tokens.data()), (std::streamsize) (tokens.size() * sizeof(int32_t)));
    const uint64_t pos_after_tok = hdr.tokens_offset + hdr.n_tokens * sizeof(int32_t);
    if (hdr.short_offset > pos_after_tok) {
        const std::vector<char> pad((size_t) (hdr.short_offset - pos_after_tok), 0);
        out.write(pad.data(), (std::streamsize) pad.size());
    }
    out.write(reinterpret_cast<const char*>(short_tbl.data()), (std::streamsize) (short_tbl.size() * sizeof(Slot)));
    out.write(reinterpret_cast<const char*>(long_tbl.data()), (std::streamsize) (long_tbl.size() * sizeof(Slot)));
    if (!out.good()) {
        err = "write failed for ngram table file: " + path;
        return false;
    }
    return true;
}

}  // namespace basalt::spec
