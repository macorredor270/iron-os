# Sourced by the disk tests. `iron_each_arch x86_64 x86_32 aarch64` runs the
# calling script once per architecture; in each run "${QEMU[@]}" boots that
# kernel with the machine and data disk the script asked for in x86-64 terms.
# IRON_ARCHS="aarch64" limits the run.
QEMU=(bash "$ROOT/tools/tests/disk-qemu.sh")

iron_each_arch() {
    if [[ -z "${IRON_ARCH:-}" ]]; then
        local arch
        for arch in ${IRON_ARCHS:-$*}; do
            echo "== $arch"
            IRON_ARCH="$arch" bash "$ROOT/tools/tests/$(basename "$0")"
        done
        exit 0
    fi
    case "$IRON_ARCH" in
        x86_64) ;; # the script builds it
        x86_32) "$ROOT/platforms/x86_32/build.sh" >/dev/null ;;
        aarch64) "$ROOT/platforms/aarch64/build.sh" >/dev/null ;;
        *)
            echo "Unknown architecture: $IRON_ARCH" >&2
            exit 1
            ;;
    esac
}
