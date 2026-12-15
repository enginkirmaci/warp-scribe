cmake_minimum_required(VERSION 3.16)

project(warp-scribe-fcitx5 VERSION 0.1.5 LANGUAGES CXX)

set(REQUIRED_FCITX_VERSION 5.1.0)
find_package(Fcitx5Core ${REQUIRED_FCITX_VERSION} REQUIRED)
find_package(Fcitx5Module REQUIRED COMPONENTS DBus)

include(GNUInstallDirs)
include("${FCITX_INSTALL_CMAKECONFIG_DIR}/Fcitx5Utils/Fcitx5CompilerSettings.cmake")

add_library(warp_scribe_commit MODULE warp_scribe_commit.cpp)
target_link_libraries(warp_scribe_commit PRIVATE Fcitx5::Core Fcitx5::Module::DBus)
target_compile_features(warp_scribe_commit PRIVATE cxx_std_17)

# Only used by the documented, owner-approved administrator fallback. The
# bundle build scripts/build-addon copies the built library and the .conf into
# the app payload; nothing here is installed by the normal build or test runs.
install(TARGETS warp_scribe_commit
    LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}/fcitx5")
install(FILES warp_scribe_commit.conf
    DESTINATION "${CMAKE_INSTALL_DATADIR}/fcitx5/addon")

include(CTest)
if(BUILD_TESTING AND EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/tests/CMakeLists.txt")
    add_subdirectory(tests)
endif()
