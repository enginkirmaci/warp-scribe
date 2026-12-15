# Tests for the Warp Scribe fcitx5 addon.
#
# test_focus_tokens is a pure unit test with a fake context (no fcitx5
# process). test_addon_dbus starts an isolated fcitx5 on a private,
# non-activating D-Bus daemon with scratch XDG directories and exercises the
# real addon through DBusFrontend input contexts. Neither touches the owner's
# fcitx5 service, bus, configuration or compositor.

add_executable(test_focus_tokens test_focus_tokens.cpp)
target_compile_features(test_focus_tokens PRIVATE cxx_std_17)
target_include_directories(test_focus_tokens PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/..")
add_test(NAME addon_focus_tokens COMMAND test_focus_tokens)

add_test(
    NAME addon_conf_version
    COMMAND "${CMAKE_COMMAND}"
            "-DCONF=${CMAKE_BINARY_DIR}/warp_scribe_commit.conf"
            "-DEXPECTED=${WARP_SCRIBE_VERSION}"
            "-P" "${CMAKE_CURRENT_SOURCE_DIR}/check_conf_version.cmake")

find_program(WARP_SCRIBE_PYTHON3 python3)
find_program(WARP_SCRIBE_FCITX5 fcitx5)
find_program(WARP_SCRIBE_DBUS_DAEMON dbus-daemon)
if(WARP_SCRIBE_PYTHON3 AND WARP_SCRIBE_FCITX5 AND WARP_SCRIBE_DBUS_DAEMON)
    add_test(
        NAME addon_dbus_fake_service
        COMMAND "${WARP_SCRIBE_PYTHON3}" "${CMAKE_CURRENT_SOURCE_DIR}/test_addon_dbus.py"
                "$<TARGET_FILE:warp_scribe_commit>"
                "${CMAKE_BINARY_DIR}/warp_scribe_commit.conf")
    set_tests_properties(addon_dbus_fake_service PROPERTIES
        ENVIRONMENT "WARP_SCRIBE_FCITX5=${WARP_SCRIBE_FCITX5};WARP_SCRIBE_DBUS_DAEMON=${WARP_SCRIBE_DBUS_DAEMON}"
        SKIP_RETURN_CODE 77
        TIMEOUT 90)
else()
    message(STATUS "fcitx5/dbus-daemon/python3 not found; addon_dbus_fake_service test not registered")
endif()
