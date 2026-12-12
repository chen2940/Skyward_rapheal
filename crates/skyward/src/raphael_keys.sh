# The stock HALs use private Binder and volatile storage. Expose only a
# read-only mapping of the secure-storage partition to the QSEE listeners.
set -eu
modern=0
keymaster=/vendor/bin/hw/android.hardware.keymaster@4.0-service-qti
test "${1:-}" = --parent
recovery_pid=$2
shift 2
if [ "${1:-}" = --modern ]; then
    modern=1
    keymaster=$2
    shift 2
fi
export PATH=/system/bin:/vendor/bin
umask 077
base=$(mktemp -d /tmp/skyward-key.XXXXXX)
chmod 0711 "$base"
children=''
ssd_node=''
system_node=''
system_mounted=0
expanded_system=0
stage='locate ROM runtime'
cleanup() {
    for child in $children; do kill -KILL "$child" 2>/dev/null || :; done
    wait || :
    if [ "$system_mounted" = 1 ]; then umount -l /system_root || :; fi
    for node in "$ssd_node" "$system_node"; do
        if [ -n "$node" ]; then losetup -d "$node" 2>/dev/null || :; fi
    done
    if [ -d "$base/apex-cache" ]; then
        umount -l "$base/apex-cache" 2>/dev/null || :
        rmdir "$base/apex-cache" || :
    fi
    if [ -d "$base/original-dev" ]; then
        umount -l "$base/original-dev" 2>/dev/null || :
        rmdir "$base/original-dev" || :
    fi
    rmdir "$base" || :
}
trap 'status=$?; if [ "$status" != 0 ]; then echo "Raphael Keymaster failed at: $stage (exit $status)" >&2; fi; cleanup' EXIT
trap 'trap - EXIT; cleanup; exit 1' TERM HUP INT

system=/system_root/system
hardware_manager="$system/bin/hwservicemanager"
if [ "$modern" = 1 ] && [ -x /system_ext/bin/hwservicemanager ]; then
    hardware_manager=/system_ext/bin/hwservicemanager
fi
property_from() {
    awk -F= -v name="$1" '$1 == name { print $2; exit }' "$2"
}
has_runtime() {
    [ -r "$system/build.prop" ] &&
    [ -d "$system/etc" ] &&
    [ -x "$system/bin/servicemanager" ] &&
    [ -x "$hardware_manager" ] &&
    { [ -x "$system/apex/com.android.runtime/bin/linker64" ] ||
      [ -f "$system/apex/com.android.runtime.apex" ]; }
}
mount_apex() {
    source=$1
    target=$2
    stage="mount APEX $source"
    mkdir "$target"
    if [ -d "$source" ]; then
        mount --bind "$source" "$target"
    else
        if [ ! -d "$base/apex-cache" ]; then
            mkdir "$base/apex-cache"
            mount -t tmpfs -o mode=0700,size=144m,nosuid,nodev,noexec tmpfs "$base/apex-cache"
        fi
        payload="$base/apex-cache/${target##*/}.img"
        unzip -p "$source.apex" apex_payload.img > "$payload"
        loop=$(losetup -r -s -f "$payload")
        if ! mount -t ext4 -o ro,noload,nosuid,nodev "$loop" "$target"; then
            losetup -d "$loop" || :
            return 1
        fi
        losetup -d "$loop"
        rm "$payload"
    fi
    echo "Raphael Keymaster APEX: $source"
}
mount_system() {
    mount -t ext4 -o ro,noload,nosuid,nodev "$1" /system_root
}
mkdir -p /system_root
if awk '$2 == "/system_root" { found=1 } END { exit !found }' /proc/mounts; then
    has_runtime || { echo 'The mounted system has no Raphael Keymaster runtime' >&2; exit 1; }
    echo 'Raphael Keymaster runtime: existing /system_root mount'
else
    system_partition=/dev/block/bootdevice/by-name/system
    if mount_system "$system_partition"; then
        system_mounted=1
    fi
    if [ "$system_mounted" = 1 ] && has_runtime; then
        echo "Raphael Keymaster runtime: $system_partition"
    elif [ "$#" = 3 ]; then
        if [ "$system_mounted" = 1 ]; then
            umount /system_root
            system_mounted=0
        fi
        system_node=$(losetup -r -s -f -o "$2" -S "$3" "$1")
        mount_system "$system_node"
        system_mounted=1
        has_runtime || { echo 'The old system slice has no Raphael Keymaster runtime' >&2; exit 1; }
        vendor_build=$(property_from ro.vendor.build.fingerprint /vendor/build.prop)
        case "$vendor_build" in
            Xiaomi/raphael/raphael:11/*) ;;
            *) echo 'The old system runtime requires its MIUI Android 11 vendor' >&2; exit 1 ;;
        esac
        if [ "$(property_from ro.system.build.fingerprint "$system/build.prop")" != "$vendor_build" ]; then
            echo 'The old system runtime and current vendor builds differ' >&2
            exit 1
        fi
        expanded_system=1
        echo "Raphael Keymaster runtime: old MIUI system in $1 at byte $2 (read-only)"
    else
        echo 'No Raphael Keymaster runtime on the current system partition' >&2
        exit 1
    fi
fi
mount -t tmpfs -o mode=0755,nosuid,nodev tmpfs /apex
mount_apex "$system/apex/com.android.runtime" /apex/com.android.runtime
if [ "$modern" = 1 ]; then
    mount_apex "$system/apex/com.android.i18n" /apex/com.android.i18n
fi
test -x /apex/com.android.runtime/bin/linker64
test -d /apex/com.android.runtime/lib64/bionic
vndk=com.android.vndk.current
vndk_base="$system/apex"
vndk_version=''
for vndk_props in /vendor/default.prop /vendor/build.prop; do
    if [ -r "$vndk_props" ]; then
        vndk_version=$(property_from ro.vndk.version "$vndk_props")
        if [ -n "$vndk_version" ]; then break; fi
    fi
done
case "$vndk_version" in
    ''|*[!0-9]*) ;;
    *)
        name="com.android.vndk.v$vndk_version"
        for dir in "$system/apex" "$system/system_ext/apex" /system_ext/apex; do
            if [ -d "$dir/$name" ] || [ -f "$dir/$name.apex" ]; then
                vndk=$name
                vndk_base=$dir
                break
            fi
        done
        ;;
esac
vndk_lib="$vndk_base/$vndk/lib64"
if [ -d "$vndk_base/$vndk" ] || [ -f "$vndk_base/$vndk.apex" ]; then
    mount_apex "$vndk_base/$vndk" "/apex/$vndk"
    vndk_lib="/apex/$vndk/lib64"
fi
stage='match ROM security patch properties'
for property in ro.build.version.release ro.build.version.security_patch ro.vendor.build.security_patch; do
    case "$property" in
        ro.vendor.*) props=/vendor/build.prop ;;
        *) props=$system/build.prop ;;
    esac
    value=$(property_from "$property" "$props")
    test -n "$value"
    if [ "$(getprop "$property")" != "$value" ]; then
        setprop "$property" "$value"
        test "$(getprop "$property")" = "$value"
    fi
done

stage='prepare isolated Binder and QSEE devices'
ssd_node=$(losetup -r -s -f /dev/block/bootdevice/by-name/ssd)
mkdir "$base/original-dev"
mount -o rbind /dev "$base/original-dev"
ssd_node="$base/original-dev/block/${ssd_node##*/}"
if [ -n "$system_node" ]; then system_node="$base/original-dev/block/${system_node##*/}"; fi
mount -t tmpfs -o mode=0755 tmpfs /dev
for node in "$base/original-dev"/*; do
    name=${node##*/}
    case "$name" in
        binder|hwbinder|vndbinder|block|qseecom|ion) ;;
        __properties__|socket) mkdir "/dev/$name"; mount --bind "$node" "/dev/$name" ;;
        *) ln -s "$node" "/dev/$name" ;;
    esac
done
mkdir -p /dev/block/platform/soc/1d84000.ufshc/by-name
ln -s /dev/block/platform/soc/1d84000.ufshc /dev/block/bootdevice
ln -s /dev/block/bootdevice/by-name /dev/block/by-name
set -- $(stat -c '%t %T' "$ssd_node")
mknod -m 0660 /dev/block/bootdevice/by-name/ssd b "$((0x$1))" "$((0x$2))"
for node in qseecom ion; do
    set -- $(stat -c '%t %T' "$base/original-dev/$node")
    mknod "/dev/$node" c "$((0x$1))" "$((0x$2))"
done
chmod 0660 /dev/qseecom
chown 1000:1026 /dev/qseecom
chmod 0664 /dev/ion
chown 1000:1000 /dev/ion

mkdir /dev/skyward-keybinder
mount -t binder binder /dev/skyward-keybinder
for node in binder hwbinder vndbinder; do
    test -c "/dev/skyward-keybinder/$node"
    chmod 0666 "/dev/skyward-keybinder/$node"
    ln -s "/dev/skyward-keybinder/$node" "/dev/$node"
done
mount --bind "$system/etc" /system/etc
if [ "$expanded_system" = 1 ] && [ ! -s /system/etc/selinux/plat_hwservice_contexts ]; then
    # Use the existing MIUI policy types when the old system slice lacks
    # its platform table. The vendor table still supplies QSEE's label.
    mount -t tmpfs -o mode=0755,nosuid,nodev,noexec tmpfs /system/etc/selinux
    printf '%s\n' \
        'android.hardware.gatekeeper::IGatekeeper u:object_r:hal_gatekeeper_hwservice:s0' \
        'android.hardware.keymaster::IKeymasterDevice u:object_r:hal_keymaster_hwservice:s0' \
        'android.hidl.base::IBase u:object_r:hidl_base_hwservice:s0' \
        'android.hidl.manager::IServiceManager u:object_r:hidl_manager_hwservice:s0' \
        'android.hidl.token::ITokenManager u:object_r:hidl_token_hwservice:s0' \
        > /system/etc/selinux/plat_hwservice_contexts
    chmod 0644 /system/etc/selinux/plat_hwservice_contexts
fi
mount -t tmpfs -o mode=0755,size=16m,nosuid,nodev,noexec tmpfs /data
linker=/apex/com.android.runtime/bin/linker64
system_lib=/apex/com.android.runtime/lib64/bionic:$system/lib64:$system/lib64/bootstrap
vendor_lib=/apex/com.android.runtime/lib64/bionic:/vendor/lib64:$vndk_lib:$system/lib64:$system/lib64/bootstrap
if [ "$modern" = 1 ]; then
    system_lib="$system_lib:/system_ext/lib64:/apex/com.android.i18n/lib64"
    vendor_lib="$vendor_lib:/system_ext/lib64:/apex/com.android.i18n/lib64"
fi
start() {
    libraries=$1
    shift
    LD_LIBRARY_PATH="$libraries" "$linker" "$@" &
    child=$!
    children="$children $child"
    echo "Raphael Keymaster helper: $1 (pid $child)"
}
start "$system_lib" "$system/bin/servicemanager"
start "$system_lib" "$hardware_manager"
start "$vendor_lib" /vendor/bin/vndservicemanager /dev/vndbinder
sleep 1
stage='wait for QSEE listeners'
start "$vendor_lib" /vendor/bin/qseecomd
start "$vendor_lib" /vendor/bin/hw/vendor.qti.hardware.qseecom@1.0-service
for second in 1 2 3 4 5 6 7 8; do
    if [ "$(getprop vendor.sys.listeners.registered)" = true ]; then break; fi
    sleep 1
done
test "$(getprop vendor.sys.listeners.registered)" = true
stage='start Keymaster and Gatekeeper'
start "$vendor_lib" "$keymaster"
keymaster_pid=$child
start "$vendor_lib" /vendor/bin/hw/android.hardware.gatekeeper@1.0-service-qti
gatekeeper_pid=$child
if [ "$modern" = 1 ]; then
    stage='start ROM Keystore2 compatibility service'
    mkdir -p /data/misc/keystore
    start "$system_lib" "$system/bin/keystore2" /data/misc/keystore
    keystore_pid=$child
fi
for child in $children; do
    if ! kill -0 "$child" 2>/dev/null; then
        status=0
        wait "$child" || status=$?
        echo "Raphael Keymaster helper pid $child exited with status $status" >&2
        exit 1
    fi
done
# The spawning thread may finish while recovery is still running.
stage='keep Keymaster, Gatekeeper and Keystore2 running'
while kill -0 "$recovery_pid" 2>/dev/null; do
    for child in "$keymaster_pid" "$gatekeeper_pid" ${keystore_pid:-}; do
        kill -0 "$child" 2>/dev/null || exit 1
    done
    sleep 1
done
