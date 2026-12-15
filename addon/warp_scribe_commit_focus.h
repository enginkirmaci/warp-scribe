// SPDX-License-Identifier: MIT
//
// Focus-session token state for the Warp Scribe fcitx5 addon. Kept free of
// fcitx5 headers so the token rules can be unit-tested against a fake context.
//
// A token is an opaque decimal string that identifies one continuous focus
// session on one input context. Empty means no focused input context. Any
// focus-out, destroyed context or change to another context invalidates the
// previous token; a token is never reused.

#ifndef WARP_SCRIBE_COMMIT_FOCUS_H_
#define WARP_SCRIBE_COMMIT_FOCUS_H_

#include <cstdint>
#include <string>

namespace warp_scribe {

class FocusTokens {
public:
    // Observe the focused context. With no focus (or a null context), the
    // current token is invalidated and an empty string is returned. While the
    // same context stays focused the same token is returned. A different
    // context gets a new, never-reused token.
    std::string observe(const void *context, bool focused) {
        if (!focused || !context) {
            clear();
            return {};
        }
        if (context_ != context) {
            context_ = context;
            token_ = ++next_;
        }
        return std::to_string(token_);
    }

    // True only when `token` is the current token for the focused `context`.
    bool isCurrent(const void *context, const std::string &token) const {
        return context && context_ == context && token_ != 0 &&
               !token.empty() && token == std::to_string(token_);
    }

    // Focus-out or destruction of `context`: invalidates its token. Focus-out
    // of some other context does not touch the current token.
    void forget(const void *context) {
        if (context && context_ == context) {
            clear();
        }
    }

    void clear() {
        context_ = nullptr;
        token_ = 0;
    }

    const void *context() const { return context_; }

private:
    const void *context_ = nullptr;
    uint64_t token_ = 0;
    uint64_t next_ = 0;
};

} // namespace warp_scribe

#endif // WARP_SCRIBE_COMMIT_FOCUS_H_
