#!/bin/sh
# Builds a portable, GLX-free Xvfb (musl libs + loader bundled, no glibc floor) and
# writes xvfb/vx-<arch>.tgz, which the Rust binary embeds. Runs inside Alpine:
#   docker run --rm -v "$PWD/xvfb:/out" alpine:3.21 sh /out/build-xvfb.sh
# Patch: Xvfb reads its xkbcomp folder from $VICUNA_XKB_BIN instead of a build-time path.
set -eu
XV=21.1.16
ARCH=$(uname -m)
apk add -q build-base meson ninja pkgconf xorgproto xtrans pixman-dev libxfont2-dev libxkbfile-dev \
  libxau-dev libxdmcp-dev libxcvt-dev nettle-dev libfontenc-dev freetype-dev libbsd-dev libmd-dev \
  libxshmfence-dev libx11-dev libxext-dev xkbcomp xkeyboard-config wget xz
cd /tmp
wget -q "https://www.x.org/releases/individual/xserver/xorg-server-$XV.tar.xz"
tar xf "xorg-server-$XV.tar.xz"
cd "xorg-server-$XV"
line=$(grep -n 'if (XkbBinDirectory != NULL) {' xkb/ddxLoad.c | cut -d: -f1)
sed -i "${line}i\\    if (getenv(\"VICUNA_XKB_BIN\")) XkbBinDirectory = getenv(\"VICUNA_XKB_BIN\");" xkb/ddxLoad.c
grep -q VICUNA_XKB_BIN xkb/ddxLoad.c
meson setup b -Dprefix=/opt/vx -Dxorg=false -Dxephyr=false -Dxnest=false -Dxvfb=true \
  -Dglx=false -Ddri1=false -Ddri2=false -Ddri3=false -Dglamor=false -Dudev=false -Dudev_kms=false -Dhal=false \
  -Dsecure-rpc=false -Dxdmcp=false -Dsystemd_logind=false -Dlibunwind=false -Dxselinux=false -Dxcsecurity=false \
  -Dxkb_dir=/opt/vx/xkb -Dxkb_bin_dir=/opt/vx/bin -Dsha1=libnettle -Ddefault_font_path=built-ins \
  -Ddocs=false -Ddevel-docs=false >/tmp/meson.log
ninja -C b hw/vfb/Xvfb >/tmp/ninja.log
O=/tmp/vx; rm -rf $O; mkdir -p $O/lib $O/bin
cp b/hw/vfb/Xvfb $O/bin/Xvfb
cp /usr/bin/xkbcomp $O/bin/xkbcomp.bin
for f in $O/bin/*; do ldd "$f" | awk '/=>/{print $3}'; done | sort -u | xargs -I{} cp -L {} $O/lib/
cp -L /lib/ld-musl-*.so.1 $O/lib/
cp -r /usr/share/X11/xkb $O/xkb
strip $O/bin/* $O/lib/*.so* 2>/dev/null || true
cat > $O/bin/xkbcomp <<'W'
#!/bin/sh
d=$(dirname "$0")
exec "$d"/../lib/ld-musl-*.so.1 --library-path "$d/../lib" "$d/xkbcomp.bin" "$@"
W
chmod 755 $O/bin/xkbcomp
tar -C /tmp -czf "/out/vx-$ARCH.tgz" vx
ls -la "/out/vx-$ARCH.tgz"
