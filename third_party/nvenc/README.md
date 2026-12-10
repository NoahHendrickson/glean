# nvEncodeAPI.h

This is NVIDIA's NVENC API header, Video Codec SDK 13.0, MIT-licensed (see the notice at the top of the file). It comes from FFmpeg's nv-codec-headers, tag `n13.0.19.1`.

SDK 13.0 needs NVIDIA driver 570 or newer on Windows, which every RTX 50 card has.

`src/platform/nvenc_sys.rs` is generated from this header for the Windows x64 (MSVC) layout:

    ./scripts/gen-nvenc-bindings.sh
