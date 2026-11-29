#!/bin/sh
# Generates test inputs with ffmpeg (test-time only; the app never uses ffmpeg).
set -e
D="$(dirname "$0")/media"; mkdir -p "$D"; cd "$D"
F="ffmpeg -hide_banner -loglevel error -y"
SRC="-f lavfi -i testsrc2=size=1280x720:rate=30:duration=20 -f lavfi -i sine=frequency=440:sample_rate=48000:duration=20"
$F $SRC -c:v libx264 -preset veryfast -g 60 -bf 2 -pix_fmt yuv420p -c:a aac -b:a 128k -movflags +faststart h264_aac_faststart.mp4
$F $SRC -c:v libx264 -preset veryfast -g 60 -bf 2 -pix_fmt yuv420p -c:a aac -b:a 128k h264_aac_moovend.mp4
$F $SRC -c:v libx265 -preset ultrafast -x265-params log-level=error:keyint=48 -tag:v hvc1 -pix_fmt yuv420p -c:a aac hevc_aac.mov
$F $SRC -c:v libx264 -preset veryfast -g 30 -c:a aac -metadata:s:v rotate=90 -display_rotation:v:0 90 rotated90.mp4 2>/dev/null || \
$F -display_rotation 90 -i h264_aac_faststart.mp4 -c copy rotated90.mp4
$F -f lavfi -i testsrc2=size=640x360:rate=25:duration=12 -c:v libx264 -preset veryfast -g 25 noaudio.mp4
$F $SRC -c:v libx264 -preset veryfast -g 30 -c:a aac -movflags frag_keyframe+empty_moov+default_base_moof fragmented.mp4
$F $SRC -c:v libx264 -preset veryfast -g 30 -c:a pcm_s16le pcm.mov
$F $SRC -c:v libx264 -preset veryfast -g 30 -c:a libopus -b:a 96k opus.mp4
$F -f lavfi -i "testsrc2=size=640x360:rate=24000/1001:duration=15" -f lavfi -i sine=frequency=300:sample_rate=44100:duration=15 -c:v libx264 -preset veryfast -bf 3 -c:a aac ntsc_44k.mp4
ls -la
# Audio with a 10 ms 1 kHz burst at every whole second (timing/sync checks).
$F -f lavfi -i testsrc2=size=640x360:rate=30:duration=20 -f lavfi -i "aevalsrc='if(lt(mod(t\,1)\,0.01)\,0.8*sin(2*PI*1000*t)\,0)':s=48000:d=20" -c:v libx264 -preset veryfast -g 30 -c:a aac -b:a 192k clicks.mp4
