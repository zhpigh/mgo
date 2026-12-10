cmake_minimum_required(VERSION 3.16)
project(mgo_mobile_ffi_napi C)

set(CMAKE_C_STANDARD 11)
set(MGO_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../../../../../..")
set(MGO_INCLUDE_DIR "${MGO_ROOT}/crates/mgo-mobile-ffi/include")
set(MGO_RUST_LIB "${CMAKE_CURRENT_SOURCE_DIR}/../../../libs/${OHOS_ARCH}/libmgo_mobile_ffi.a")

add_library(mgo_mobile_ffi SHARED mgo_napi.c)
target_include_directories(mgo_mobile_ffi PRIVATE "${MGO_INCLUDE_DIR}")
target_link_libraries(mgo_mobile_ffi PUBLIC "${MGO_RUST_LIB}" ace_napi.z)
