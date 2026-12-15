// SPDX-License-Identifier: MIT
//
// Pure unit test for the focus-token state machine with a fake context.
// No fcitx5 process, D-Bus or compositor is involved.

#include <cstdlib>
#include <iostream>
#include <string>

#include "warp_scribe_commit_focus.h"

namespace {

int failures = 0;

void expect(bool condition, const char *what) {
    if (!condition) {
        ++failures;
        std::cerr << "FAIL: " << what << "\n";
    }
}

} // namespace

int main() {
    warp_scribe::FocusTokens tokens;
    int contextA = 0;
    int contextB = 0;
    int contextC = 0;

    // No focused context: empty token, nothing valid.
    expect(tokens.observe(nullptr, false).empty(), "no context -> empty token");
    expect(!tokens.isCurrent(&contextA, ""), "empty token is never current");
    expect(!tokens.isCurrent(&contextA, "1"),
           "arbitrary token with no observed focus is stale");

    // Current focus gets a non-empty opaque token, stable while focus stays.
    const std::string tokenA1 = tokens.observe(&contextA, true);
    expect(!tokenA1.empty(), "focused context -> non-empty token");
    expect(tokens.observe(&contextA, true) == tokenA1,
           "same focused context -> same token");
    expect(tokens.isCurrent(&contextA, tokenA1),
           "current token validates on its context");
    expect(!tokens.isCurrent(&contextA, ""), "empty token rejected");
    expect(!tokens.isCurrent(&contextA, tokenA1 + "x"),
           "modified token rejected");
    expect(!tokens.isCurrent(&contextB, tokenA1),
           "token rejected on another context");

    // Focus-out invalidates the token; returning to the same context later
    // gets a fresh token, never the old one.
    tokens.forget(&contextA);
    expect(!tokens.isCurrent(&contextA, tokenA1),
           "token stale after focus-out");
    expect(tokens.observe(nullptr, false).empty(),
           "no focus -> empty token after focus-out");
    const std::string tokenA2 = tokens.observe(&contextA, true);
    expect(!tokenA2.empty() && tokenA2 != tokenA1,
           "same context after focus-out gets a new token");
    expect(!tokens.isCurrent(&contextA, tokenA1),
           "old token stays stale after refocus");
    expect(tokens.isCurrent(&contextA, tokenA2), "new token validates");

    // Focus moves from A to B: A's token is stale on B and never commits into
    // the new field; B's own token is required.
    const std::string tokenB1 = tokens.observe(&contextB, true);
    expect(tokenB1 != tokenA2, "focus move allocates a new token");
    expect(!tokens.isCurrent(&contextA, tokenA2),
           "old context no longer current after focus move");
    expect(!tokens.isCurrent(&contextB, tokenA2),
           "A's token rejected on B after focus move");
    expect(tokens.isCurrent(&contextB, tokenB1), "B's token validates");
    expect(!tokens.isCurrent(&contextA, tokenB1),
           "B's token rejected on A");

    // Focus-out of an unrelated context does not disturb the current token.
    tokens.forget(&contextC);
    expect(tokens.isCurrent(&contextB, tokenB1),
           "unrelated focus-out keeps current token");

    // Going back to A gets yet another token; no token is reused.
    const std::string tokenA3 = tokens.observe(&contextA, true);
    expect(tokenA3 != tokenA1 && tokenA3 != tokenA2,
           "revisited context gets a fresh token");
    expect(!tokens.isCurrent(&contextA, tokenA1) &&
               !tokens.isCurrent(&contextA, tokenA2),
           "all earlier tokens stale");

    // A focus-out for A invalidates, then no-focus observe keeps it empty.
    tokens.forget(&contextA);
    expect(!tokens.isCurrent(&contextA, tokenA3),
           "token invalid after second focus-out");
    expect(tokens.observe(nullptr, false).empty(),
           "empty after losing focus");

    // Two contexts at the same address are still separated by focus events,
    // and destroyed-context handling uses the same forget path.
    int reused = 0;
    const std::string tokenR1 = tokens.observe(&reused, true);
    tokens.forget(&reused);
    const std::string tokenR2 = tokens.observe(&reused, true);
    expect(tokenR1 != tokenR2,
           "a destroyed and recreated context at the same address gets a "
           "new token");
    expect(!tokens.isCurrent(&reused, tokenR1),
           "old token for destroyed context stays stale");

    if (failures != 0) {
        std::cerr << failures << " failure(s)\n";
        return EXIT_FAILURE;
    }
    std::cout << "focus-token unit test: all checks passed\n";
    return EXIT_SUCCESS;
}
