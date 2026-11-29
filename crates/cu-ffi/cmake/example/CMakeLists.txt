# Builds examples/c/example.c through the CMake package. From this directory:
#
#   cmake -S . -B build -DComputerUse_DIR=.. -DComputerUse_LIBRARY_DIR=<repo>/target/release
#   cmake --build build && ./build/example
cmake_minimum_required(VERSION 3.16)
project(computer_use_example C)

find_package(ComputerUse REQUIRED)

add_executable(example ../../examples/c/example.c)
set_target_properties(example PROPERTIES C_STANDARD 11 C_STANDARD_REQUIRED ON)
target_link_libraries(example PRIVATE ComputerUse::computer_use)
