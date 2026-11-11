#!/usr/bin/env bash
# 重新生成资源浏览测试包（需要 aapt2 与 Android SDK 的 android.jar）：
#   ANDROID_JAR=$ANDROID_HOME/platforms/android-36/android.jar ./make.sh
# 产出：plain.apk（正常资源名 + 一个资源表外的 res 文件 + assets 目录）、
#       obfuscated.apk（aapt2 optimize 缩短路径并折叠资源名）。
set -euo pipefail
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an android.jar}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
res=$work/res
mkdir -p "$res"/mipmap-anydpi-v26 "$res"/mipmap-xxhdpi "$res"/drawable "$res"/drawable-mdpi "$res"/drawable-xxhdpi "$res"/drawable-night-v31 \
  "$res"/font "$res"/raw "$res"/values "$work"/assets/fonts/extra "$work"/assets/data
png() { printf '\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xf8\xcf\xc0\xf0\x1f\0\x05\0\x01\xff\x89\x99=\x1d\0\0\0\0IEND\xaeB`\x82'; }
png > "$res"/drawable-mdpi/logo.png
png > "$res"/drawable-xxhdpi/logo.png
png > "$res"/drawable-night-v31/logo.png
# 同一资源混着 anydpi 的 XML 与各密度 PNG（launcher 图标的常见形态）。
png > "$res"/mipmap-xxhdpi/ic.png
cat > "$res"/mipmap-anydpi-v26/ic.xml <<'X'
<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android"><background android:drawable="@drawable/box"/><foreground android:drawable="@drawable/vec"/></adaptive-icon>
X
cat > "$res"/drawable/vec.xml <<'X'
<vector xmlns:android="http://schemas.android.com/apk/res/android" android:width="24dp" android:height="24dp" android:viewportWidth="24" android:viewportHeight="24">
  <path android:fillColor="@color/brand" android:pathData="M0,0h24v24h-24z"/>
</vector>
X
cat > "$res"/drawable/box.xml <<'X'
<shape xmlns:android="http://schemas.android.com/apk/res/android"><solid android:color="@color/brand"/></shape>
X
printf '\0\1\0\0fake-font' > "$res"/font/sans.ttf
printf 'raw-bytes' > "$res"/raw/blob.bin
cat > "$res"/values/values.xml <<'X'
<resources><color name="brand">#FF2F7BF5</color><string name="app">Test</string></resources>
X
printf '{}' > "$work"/assets/data/config.json
printf 'otf' > "$work"/assets/fonts/extra/a.otf
printf 'b' > "$work"/assets/fonts/b.ttf
printf 'root' > "$work"/assets/readme.txt
cat > "$work"/AndroidManifest.xml <<'X'
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="com.example.res"><application/></manifest>
X
aapt2 compile --dir "$res" -o "$work"/res.zip
aapt2 link -I "$ANDROID_JAR" --manifest "$work"/AndroidManifest.xml -A "$work"/assets \
  -o "$work"/plain.apk "$work"/res.zip
aapt2 optimize --shorten-resource-paths --collapse-resource-names -o "$work"/obf.apk "$work"/plain.apk
# 资源表外的 res 文件（有些加固 / 打包工具会塞进来）。
python3 - "$work"/plain.apk <<'P'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "a") as z:
    z.writestr("res/stray/extra.png", bytes.fromhex("89504e470d0a1a0a"))
P
cp "$work"/plain.apk plain.apk
cp "$work"/obf.apk obfuscated.apk
