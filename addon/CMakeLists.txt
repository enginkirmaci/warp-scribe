cmake_minimum_required(VERSION 3.16)

# The addon version comes from the app version (../version.toml, written only
# by scripts/version.py) unless the caller explicitly overrides it, e.g. a
# release build passing -DWARP_SCRIBE_VERSION=x.y.z. No old/hard-coded addon
# version remains.
set(WARP_SCRIBE_VERSION "" CACHE STRING
    "Warp Scribe app version for the addon; empty reads ../version.toml")
set(_warp_scribe_version_file "${CMAKE_CURRENT_SOURCE_DIR}/../version.toml")
if(NOT WARP_SCRIBE_VERSION)
    if(EXISTS "${_warp_scribe_version_file}")
        file(STRINGS "${_warp_scribe_version_file}" _warp_scribe_version_line
             REGEX "^[ \t]*version[ \t]*=")
        if(_warp_scribe_version_line MATCHES
           "^[ \t]*version[ \t]*=[ \t]*\"([^\"]+)\"")
            set(WARP_SCRIBE_VERSION "${CMAKE_MATCH_1}")
        endif()
    endif()
endif()
if(NOT WARP_SCRIBE_VERSION)
    message(FATAL_ERROR
        "Warp Scribe addon version is unknown: pass -DWARP_SCRIBE_VERSION=x.y.z "
        "or keep ../version.toml readable")
endif()
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS
             "${_warp_scribe_version_file}")

project(warp-scribe-fcitx5 VERSION ${WARP_SCRIBE_VERSION} LANGUAGES CXX)

set(REQUIRED_FCITX_VERSION 5.1.0)
find_package(Fcitx5Core ${REQUIRED_FCITX_VERSION} REQUIRED)
find_package(Fcitx5Module REQUIRED COMPONENTS DBus)

include(GNUInstallDirs)
include("${FCITX_INSTALL_CMAKECONFIG_DIR}/Fcitx5Utils/Fcitx5CompilerSettings.cmake")

add_library(warp_scribe_commit MODULE warp_scribe_commit.cpp)
target_link_libraries(warp_scribe_commit PRIVATE Fcitx5::Core Fcitx5::Module::DBus)
target_compile_features(warp_scribe_commit PRIVATE cxx_std_17)
target_compile_definitions(warp_scribe_commit PRIVATE
    WARP_SCRIBE_ADDON_VERSION="${WARP_SCRIBE_VERSION}")

configure_file(
    "${CMAKE_CURRENT_SOURCE_DIR}/warp_scribe_commit.conf"
    "${CMAKE_CURRENT_BINARY_DIR}/warp_scribe_commit.conf"
    @ONLY)

# Default install is the app payload layout used by scripts/build-addon and
# the release/suite bundles. Only an explicit, owner-approved administrator
# fallback installs into the system fcitx5 directories. Nothing is installed
# by a normal build or test run.
option(WARP_SCRIBE_ADDON_SYSTEM_INSTALL
    "Install into /usr fcitx5 directories (admin fallback, explicit only)" OFF)
if(WARP_SCRIBE_ADDON_SYSTEM_INSTALL)
    install(TARGETS warp_scribe_commit
        LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}/fcitx5")
    install(FILES "${CMAKE_CURRENT_BINARY_DIR}/warp_scribe_commit.conf"
        DESTINATION "${CMAKE_INSTALL_DATADIR}/fcitx5/addon")
else()
    install(TARGETS warp_scribe_commit
        LIBRARY DESTINATION "share/warp-scribe/fcitx5")
    install(FILES "${CMAKE_CURRENT_BINARY_DIR}/warp_scribe_commit.conf"
        DESTINATION "share/warp-scribe/fcitx5")
    install(FILES "${CMAKE_CURRENT_SOURCE_DIR}/../LICENSE"
                  "${CMAKE_CURRENT_SOURCE_DIR}/../NOTICE"
        DESTINATION "share/warp-scribe")
endif()

include(CTest)
if(BUILD_TESTING AND EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/tests/CMakeLists.txt")
    add_subdirectory(tests)
endif()
