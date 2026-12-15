// SPDX-License-Identifier: MIT
//
// Warp Scribe's fcitx5 addon: commits text and shows preedit on the focused
// input context over D-Bus. Derived from the omarchy-scribe fcitx5 addon
// (Copyright (c) 2026 Scribe contributors, MIT); see LICENSE and NOTICE in
// this directory. The addon id, library, object path and interface are
// distinct from the installed old /scribe addon, which stays untouched.

#include <memory>
#include <string>

#include <fcitx-utils/dbus/bus.h>
#include <fcitx-utils/dbus/objectvtable.h>
#include <fcitx-utils/log.h>
#include <fcitx-utils/trackableobject.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addoninstance.h>
#include <fcitx/addonmanager.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/text.h>
#include <fcitx/userinterface.h>

#include "dbus_public.h"
#include "warp_scribe_commit_focus.h"

namespace fcitx {
namespace {

FCITX_DEFINE_LOG_CATEGORY(warpScribeCommitLog, "warp_scribe_commit");

#define WARP_SCRIBE_COMMIT_DEBUG() FCITX_LOGC(warpScribeCommitLog, Debug)
#define WARP_SCRIBE_COMMIT_ERROR() FCITX_LOGC(warpScribeCommitLog, Error)

constexpr char kObjectPath[] = "/warp_scribe";
constexpr char kInterface[] = "io.github.enginkirmaci.WarpScribe1";

#ifndef WARP_SCRIBE_ADDON_VERSION
#define WARP_SCRIBE_ADDON_VERSION "0.0.0-dev"
#endif

} // namespace

class WarpScribeCommitModule;

class WarpScribeCommitService : public dbus::ObjectVTable<WarpScribeCommitService> {
public:
    explicit WarpScribeCommitService(WarpScribeCommitModule *module)
        : module_(module) {}

    std::string version();
    std::string getFocusToken();
    bool setPreeditFor(const std::string &token, const std::string &text);
    bool commitStringFor(const std::string &token, const std::string &text);
    bool commitString(const std::string &text);
    bool setPreedit(const std::string &text);

private:
    WarpScribeCommitModule *module_;

    FCITX_OBJECT_VTABLE_METHOD(version, "Version", "", "s");
    FCITX_OBJECT_VTABLE_METHOD(getFocusToken, "GetFocusToken", "", "s");
    FCITX_OBJECT_VTABLE_METHOD(setPreeditFor, "SetPreeditFor", "ss", "b");
    FCITX_OBJECT_VTABLE_METHOD(commitStringFor, "CommitStringFor", "ss", "b");
    FCITX_OBJECT_VTABLE_METHOD(commitString, "CommitString", "s", "b");
    FCITX_OBJECT_VTABLE_METHOD(setPreedit, "SetPreedit", "s", "b");
};

class WarpScribeCommitModule : public AddonInstance {
public:
    explicit WarpScribeCommitModule(Instance *instance);

    std::string version();
    std::string getFocusToken();
    bool setPreeditFor(const std::string &token, const std::string &text);
    bool commitStringFor(const std::string &token, const std::string &text);
    bool commitString(const std::string &text);
    bool setPreedit(const std::string &text);

private:
    InputContext *focusedInputContext() const;
    void clearPreedit();

    Instance *instance_;
    FCITX_ADDON_DEPENDENCY_LOADER(dbus, instance_->addonManager());
    std::unique_ptr<WarpScribeCommitService> service_;
    warp_scribe::FocusTokens focusTokens_;
    TrackableObjectReference<InputContext> preeditIc_;
    std::unique_ptr<HandlerTableEntry<EventHandler>> focusOutHandler_;
    std::unique_ptr<HandlerTableEntry<EventHandler>> destroyedHandler_;
};

WarpScribeCommitModule::WarpScribeCommitModule(Instance *instance)
    : instance_(instance) {
    AddonInstance *dbusAddon = dbus();
    dbus::Bus *bus =
        dbusAddon ? dbusAddon->call<IDBusModule::bus>() : nullptr;
    if (!bus) {
        WARP_SCRIBE_COMMIT_ERROR()
            << "fcitx5 dbus addon unavailable; /warp_scribe is not exported";
        return;
    }

    auto service = std::make_unique<WarpScribeCommitService>(this);
    if (!bus->addObjectVTable(kObjectPath, kInterface, *service)) {
        WARP_SCRIBE_COMMIT_ERROR()
            << "failed to export " << kInterface << " at " << kObjectPath;
        return;
    }
    service_ = std::move(service);

    // Use the non-template watchEvent overload so the addon builds against
    // every fcitx5 5.1.x header set (the templated overload is newer than
    // 5.1.7, which the CI distribution ships).
    focusOutHandler_ = instance_->watchEvent(
        EventType::InputContextFocusOut, EventWatcherPhase::Default,
        [this](Event &raw) {
            auto &event = static_cast<FocusOutEvent &>(raw);
            InputContext *ic = event.inputContext();
            if (preeditIc_.get() == ic) {
                clearPreedit();
            }
            focusTokens_.forget(ic);
        });

    destroyedHandler_ = instance_->watchEvent(
        EventType::InputContextDestroyed, EventWatcherPhase::Default,
        [this](Event &raw) {
            auto &event = static_cast<InputContextDestroyedEvent &>(raw);
            InputContext *ic = event.inputContext();
            if (preeditIc_.get() == ic) {
                preeditIc_.unwatch();
            }
            focusTokens_.forget(ic);
        });

    WARP_SCRIBE_COMMIT_DEBUG() << "exported " << kInterface << " at "
                              << kObjectPath << " version "
                              << WARP_SCRIBE_ADDON_VERSION;
}

InputContext *WarpScribeCommitModule::focusedInputContext() const {
    InputContext *ic = instance_->mostRecentInputContext();
    return (ic && ic->hasFocus()) ? ic : nullptr;
}

std::string WarpScribeCommitModule::version() {
    return WARP_SCRIBE_ADDON_VERSION;
}

std::string WarpScribeCommitModule::getFocusToken() {
    InputContext *ic = focusedInputContext();
    if (!ic) {
        focusTokens_.clear();
        return {};
    }
    // A different context is focused than the one that owned the token.
    // Clear any preedit Warp Scribe left on the old context; focus-out
    // normally did this already, and nothing else is touched.
    if (focusTokens_.context() != ic && preeditIc_.isValid() &&
        preeditIc_.get() != ic) {
        clearPreedit();
    }
    return focusTokens_.observe(ic, true);
}

bool WarpScribeCommitModule::setPreeditFor(const std::string &token,
                                           const std::string &text) {
    InputContext *ic = focusedInputContext();
    if (!ic || !focusTokens_.isCurrent(ic, token)) {
        // Stale or empty token: touch no client, clear nothing.
        return false;
    }

    if (preeditIc_.isValid() && preeditIc_.get() != ic) {
        // Only Warp Scribe's own preedit on the previous context is cleared.
        clearPreedit();
    }

    if (text.empty()) {
        if (preeditIc_.get() == ic) {
            clearPreedit();
        }
        return true;
    }

    Text preedit;
    preedit.append(text, TextFormatFlag::Underline);
    preedit.setCursor(static_cast<int>(text.size()));

    if (ic->capabilityFlags().test(CapabilityFlag::Preedit)) {
        ic->inputPanel().setClientPreedit(preedit);
        ic->updatePreedit();
    } else {
        ic->inputPanel().setPreedit(preedit);
        ic->updateUserInterface(UserInterfaceComponent::InputPanel);
    }

    preeditIc_ = ic->watch();
    return true;
}

bool WarpScribeCommitModule::commitStringFor(const std::string &token,
                                             const std::string &text) {
    InputContext *ic = focusedInputContext();
    if (!ic || !focusTokens_.isCurrent(ic, token)) {
        // Stale or empty token: touch no client, commit nothing.
        return false;
    }

    // Clear Warp Scribe's preedit on this context before inserting so the
    // client sees the preedit removed and the final text inserted, not both.
    if (preeditIc_.get() == ic) {
        clearPreedit();
    }
    if (!text.empty()) {
        ic->commitString(text);
    }
    return true;
}

bool WarpScribeCommitModule::commitString(const std::string &text) {
    InputContext *ic = instance_->mostRecentInputContext();
    if (!ic || !ic->hasFocus()) {
        return false;
    }

    // A voice preedit on this context is replaced by the commit. Clear it
    // first so the client sees one transition, not two.
    if (preeditIc_.get() == ic) {
        clearPreedit();
    }
    if (!text.empty()) {
        ic->commitString(text);
    }
    return true;
}

bool WarpScribeCommitModule::setPreedit(const std::string &text) {
    InputContext *ic = instance_->mostRecentInputContext();
    if (!ic || !ic->hasFocus()) {
        return false;
    }

    if (preeditIc_.isValid() && preeditIc_.get() != ic) {
        // Focus moved to another field mid-take. Drop the stale preedit and
        // tell the caller to stop; never retarget silently.
        clearPreedit();
        return false;
    }

    Text preedit;
    if (!text.empty()) {
        preedit.append(text, TextFormatFlag::Underline);
        preedit.setCursor(static_cast<int>(text.size()));
    }

    if (ic->capabilityFlags().test(CapabilityFlag::Preedit)) {
        ic->inputPanel().setClientPreedit(preedit);
        ic->updatePreedit();
    } else {
        ic->inputPanel().setPreedit(preedit);
        ic->updateUserInterface(UserInterfaceComponent::InputPanel);
    }

    preeditIc_ = text.empty()
                     ? TrackableObjectReference<InputContext>()
                     : ic->watch();
    return true;
}

void WarpScribeCommitModule::clearPreedit() {
    if (!preeditIc_.isValid()) {
        preeditIc_.unwatch();
        return;
    }
    InputContext *ic = preeditIc_.get();
    if (!ic) {
        preeditIc_.unwatch();
        return;
    }
    Text empty;
    ic->inputPanel().setClientPreedit(empty);
    ic->inputPanel().setPreedit(empty);
    ic->updatePreedit();
    ic->updateUserInterface(UserInterfaceComponent::InputPanel);
    preeditIc_.unwatch();
}

std::string WarpScribeCommitService::version() {
    return module_->version();
}

std::string WarpScribeCommitService::getFocusToken() {
    return module_->getFocusToken();
}

bool WarpScribeCommitService::setPreeditFor(const std::string &token,
                                            const std::string &text) {
    return module_->setPreeditFor(token, text);
}

bool WarpScribeCommitService::commitStringFor(const std::string &token,
                                              const std::string &text) {
    return module_->commitStringFor(token, text);
}

bool WarpScribeCommitService::commitString(const std::string &text) {
    return module_->commitString(text);
}

bool WarpScribeCommitService::setPreedit(const std::string &text) {
    return module_->setPreedit(text);
}

class WarpScribeCommitFactory : public AddonFactory {
public:
    AddonInstance *create(AddonManager *manager) override {
        return new WarpScribeCommitModule(manager->instance());
    }
};

} // namespace fcitx

#ifdef FCITX_ADDON_FACTORY_V2
FCITX_ADDON_FACTORY_V2(warp_scribe_commit, fcitx::WarpScribeCommitFactory);
#else
FCITX_ADDON_FACTORY(fcitx::WarpScribeCommitFactory);
#endif
