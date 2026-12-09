#!/usr/bin/env bash
set -euo pipefail

out=$(realpath -m "${1:?usage: build-raphael-media.sh OUTPUT_DIR}")
script_dir=$(cd -- "$(dirname -- "$0")" && pwd)
ndk=$(realpath "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to the Linux Android NDK}")/toolchains/llvm/prebuilt/linux-x86_64/bin
version=8.1.4
sha=8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
mkdir -p -- "$out"
archive="$out/ffmpeg-$version.tar.xz"
if [[ ! -f "$archive" ]]; then
    curl -fLSs --retry 2 "https://ffmpeg.org/releases/ffmpeg-$version.tar.xz" -o "$archive.download"
    printf '%s  %s\n' "$sha" "$archive.download" | sha256sum --strict -c -
    mv -- "$archive.download" "$archive"
fi
printf '%s  %s\n' "$sha" "$archive" | sha256sum --strict -c -
if [[ ! -f "$out/ffmpeg-$version/configure" ]]; then
    tar -xJf "$archive" -C "$out"
fi
mkdir -p -- "$out/android-arm64"
cd -- "$out/android-arm64"
"../ffmpeg-$version/configure" --target-os=android --arch=aarch64 --enable-cross-compile \
    --cc="$ndk/aarch64-linux-android30-clang" --ar="$ndk/llvm-ar" --nm="$ndk/llvm-nm" \
    --ranlib="$ndk/llvm-ranlib" --strip="$ndk/llvm-strip" --extra-ldflags=-static \
    --disable-autodetect --disable-everything --disable-network --disable-devices \
    --disable-doc --disable-debug --disable-ffplay --disable-shared \
    --enable-static --enable-ffmpeg --enable-ffprobe --enable-swscale --enable-swresample \
    --enable-protocol=fd,pipe --enable-demuxer=mov,matroska,avi,mpegps,mpegts,mp3,flac,wav,aac,ogg \
    --enable-parser=h264,hevc,vp8,vp9,av1,mpeg4video,mpegvideo,mpegaudio,aac,flac,vorbis,opus \
    --enable-decoder=h264,hevc,vp8,vp9,av1,mpeg4,mpeg1video,mpeg2video,mjpeg,mp3,aac,alac,flac,vorbis,opus,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le,pcm_u8 \
    --enable-filter=fps,crop,scale,pad,format,null,trim,transpose,hflip,vflip,rotate,aresample,aformat,anull,atrim \
    --enable-encoder=rawvideo,pcm_s16le --enable-muxer=rawvideo,pcm_s16le,image2pipe
make -j "${SKYWARD_MEDIA_JOBS:-4}" ffmpeg ffprobe
install -m 755 ffmpeg "$out/skyward-ffmpeg"
install -m 755 ffprobe "$out/skyward-ffprobe"
install -m 644 "../ffmpeg-$version/COPYING.LGPLv2.1" "$out/ffmpeg-LGPL-2.1.txt"

alsa="$out/tinyalsa-2.0.0.tar.gz"
alsa_sha=573ae0b2d3480851c1d2a12503ead2beea27f92d44ed47b74b553ba947994ef1
if [[ ! -f "$alsa" ]]; then
    curl -fLSs --retry 2 https://codeload.github.com/tinyalsa/tinyalsa/tar.gz/refs/tags/v2.0.0 -o "$alsa.download"
    printf '%s  %s\n' "$alsa_sha" "$alsa.download" | sha256sum --strict -c -
    mv -- "$alsa.download" "$alsa"
fi
printf '%s  %s\n' "$alsa_sha" "$alsa" | sha256sum --strict -c -
if [[ ! -f "$out/tinyalsa-2.0.0/src/pcm.c" ]]; then
    tar -xzf "$alsa" -C "$out"
fi
alsa_src="$out/tinyalsa-2.0.0"
"$ndk/aarch64-linux-android30-clang" -static -Os -s -I"$alsa_src/include" \
    "$script_dir/raphael-media-pcm.c" "$alsa_src/src/pcm.c" "$alsa_src/src/pcm_hw.c" \
    "$alsa_src/src/mixer.c" "$alsa_src/src/mixer_hw.c" -o "$out/skyward-tinyplay"
install -m 644 "$alsa_src/LICENSE" "$out/tinyalsa-LICENSE.txt"
