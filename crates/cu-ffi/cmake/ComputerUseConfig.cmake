# CMake package for the computer-use C library.
#
#   find_package(ComputerUse REQUIRED)          # add -DComputerUse_ROOT=<prefix> if needed
#   target_link_libraries(app PRIVATE ComputerUse::computer_use)
#
# Works from an install prefix (scripts/install.sh puts this file in
# <prefix>/lib/cmake/ComputerUse) and straight from a source checkout, where the header is
# in crates/cu-ffi/include and the library wherever cargo put it:
#
#   cmake -DComputerUse_DIR=<repo>/crates/cu-ffi/cmake \
#         -DComputerUse_LIBRARY_DIR=<repo>/target/release ...
#
# Set ComputerUse_USE_STATIC=ON to link libcu_ffi.a instead of the shared library.
#
# Defines the imported target ComputerUse::computer_use and the variables
# ComputerUse_INCLUDE_DIR, ComputerUse_LIBRARY and ComputerUse_VERSION (when known).

include(FindPackageHandleStandardArgs)

get_filename_component(_cu_config_dir "${CMAKE_CURRENT_LIST_DIR}" ABSOLUTE)
# <prefix>/lib/cmake/ComputerUse → <prefix>; or crates/cu-ffi/cmake → crates/cu-ffi.
get_filename_component(_cu_install_prefix "${_cu_config_dir}/../../.." ABSOLUTE)
get_filename_component(_cu_source_dir "${_cu_config_dir}/.." ABSOLUTE)

find_path(ComputerUse_INCLUDE_DIR
  NAMES computer_use.h
  HINTS "${ComputerUse_ROOT}/include" "${_cu_install_prefix}/include" "${_cu_source_dir}/include"
  NO_DEFAULT_PATH)
find_path(ComputerUse_INCLUDE_DIR NAMES computer_use.h)

if(ComputerUse_USE_STATIC)
  set(_cu_names libcu_ffi.a cu_ffi.lib)
else()
  set(_cu_names cu_ffi)
endif()
find_library(ComputerUse_LIBRARY
  NAMES ${_cu_names}
  HINTS "${ComputerUse_LIBRARY_DIR}" "${ComputerUse_ROOT}/lib" "${_cu_install_prefix}/lib"
  NO_DEFAULT_PATH)
find_library(ComputerUse_LIBRARY NAMES ${_cu_names})

if(EXISTS "${_cu_config_dir}/ComputerUseVersion.txt")
  file(STRINGS "${_cu_config_dir}/ComputerUseVersion.txt" ComputerUse_VERSION LIMIT_COUNT 1)
endif()

find_package_handle_standard_args(ComputerUse
  REQUIRED_VARS ComputerUse_LIBRARY ComputerUse_INCLUDE_DIR
  VERSION_VAR ComputerUse_VERSION)

if(ComputerUse_FOUND AND NOT TARGET ComputerUse::computer_use)
  add_library(ComputerUse::computer_use UNKNOWN IMPORTED)
  set_target_properties(ComputerUse::computer_use PROPERTIES
    IMPORTED_LOCATION "${ComputerUse_LIBRARY}"
    IMPORTED_LINK_INTERFACE_LANGUAGES "C"
    INTERFACE_INCLUDE_DIRECTORIES "${ComputerUse_INCLUDE_DIR}")
  if(ComputerUse_USE_STATIC)
    # A static Rust library needs the system libraries its dependencies link against.
    # ComputerUseStaticLibs.txt is written by scripts/install.sh from what rustc reports
    # (`--print native-static-libs`); set ComputerUse_STATIC_LIBS yourself to override.
    if(NOT DEFINED ComputerUse_STATIC_LIBS AND EXISTS "${_cu_config_dir}/ComputerUseStaticLibs.txt")
      file(STRINGS "${_cu_config_dir}/ComputerUseStaticLibs.txt" _cu_static_libs LIMIT_COUNT 1)
      # CMake de-duplicates repeated link items, which would strip the `-framework` words from
      # `-framework A -framework B`; pass each pair as one item instead.
      string(REGEX REPLACE "-framework +([A-Za-z0-9_.]+)" "-Wl,-framework,\\1"
        _cu_static_libs "${_cu_static_libs}")
      separate_arguments(ComputerUse_STATIC_LIBS NATIVE_COMMAND "${_cu_static_libs}")
    endif()
    if(ComputerUse_STATIC_LIBS)
      set_property(TARGET ComputerUse::computer_use
        PROPERTY INTERFACE_LINK_LIBRARIES "${ComputerUse_STATIC_LIBS}")
    endif()
  endif()
endif()

mark_as_advanced(ComputerUse_INCLUDE_DIR ComputerUse_LIBRARY)
unset(_cu_config_dir)
unset(_cu_install_prefix)
unset(_cu_source_dir)
unset(_cu_names)
