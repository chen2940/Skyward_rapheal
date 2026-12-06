# Runs in a private mount namespace. The stock services get volatile data,
# private binder devices, and loop copies of the modem's writable storage.
set -eu
export PATH=/system/bin:/vendor/bin
umask 077
ready=$1
owned_module=$2
runtime=$3
wlan_control=$4
shift 4
base=$(mktemp -d /tmp/skyward-raphael-radio.XXXXXX)
# The stock services can drop privileges and still need to traverse /dev aliases.
chmod 0711 "$base"
children=''
loops=''
old_system_node=''
old_system_mounted=0
requested=0
stamp() {
    read -r uptime idle < /proc/uptime
    printf '[%s] %s\n' "$uptime" "$1"
}
stamp 'Starting Raphael radio setup'
wlan_command() {
    # The kernel control device expects the whole NUL-terminated command
    # in one write. A shell printf can write it in pieces.
    printf '%s\000' "$1" > "$base/wlan-command"
    dd if="$base/wlan-command" of=/dev/wlan bs="$((${#1} + 1))" count=1 conv=notrunc status=none
}
cleanup() {
    rm -f "$ready"
    if [ "$requested" = 1 ] && [ -c /dev/wlan ]; then
        wlan_command OFF || :
    fi
    # Remove the module while its modem service is still running. Otherwise
    # the ICNSS recovery path retains stale interfaces for the next enable.
    if [ "$owned_module" = 1 ] && [ -d /sys/module/wlan ]; then
        timeout 2 rmmod wlan || echo 'Could not unload the Raphael WLAN module'
    fi
    for child in $children; do kill -KILL "$child" 2>/dev/null || :; done
    if [ "$old_system_mounted" = 1 ]; then umount -l "$base/old-system" || :; fi
    if [ -n "$old_system_node" ]; then losetup -d "$old_system_node" || :; fi
    for loop in $loops; do losetup -d "$loop" || :; done
    wait || :
    umount -l "$base/binder" 2>/dev/null || :
    umount -l "$base/dev" 2>/dev/null || :
    rm -f "$base/wlan-command"
    rm -rf "$base/rmt-dev"
    rmdir "$base/old-system" 2>/dev/null || :
    rmdir "$base/binder" "$base/dev" "$base" 2>/dev/null || :
}
trap cleanup EXIT
trap 'trap - EXIT; trap "" TERM HUP INT; cleanup; exit 1' TERM HUP INT
mkdir "$base/dev" "$base/binder"
mount --bind /dev "$base/dev"
mount -t tmpfs -o mode=0755 tmpfs /dev
copy_device_links() {
    for node in "$base/dev"/*; do
        name=${node##*/}
        case "$name" in
            binder|hwbinder|vndbinder) ;;
            block|__properties__|socket) mkdir "/dev/$name"; mount --bind "$node" "/dev/$name" ;;
            *) set -- "$@" "$node" ;;
        esac
    done
    ln -s "$@" /dev/
}
copy_device_links
stamp 'Private radio devices ready'
mount -t binder binder "$base/binder"
for node in binder hwbinder vndbinder; do
    test -c "$base/binder/$node"
    ln -s "$base/binder/$node" "/dev/$node"
done

if [ "$runtime" = standalone ]; then
    bundle=/skyward/raphael-radio
    test -x "$bundle/bin/qrtr-ns"
    mount -t tmpfs -o mode=0755,nosuid,nodev tmpfs /vendor
    ln -s "$bundle/bin" "$bundle/lib64" "$bundle/etc" /vendor/
    (umask 022; mkdir -p /vendor/firmware_mnt /vendor/rfs/msm/mpss/readonly/vendor)
    mount --bind /firmware /vendor/firmware_mnt
    ln -s /etc/firmware /vendor/firmware
    ln -s /vendor/firmware_mnt /vendor/rfs/msm/mpss/readonly/firmware
    ln -s /vendor/firmware /vendor/rfs/msm/mpss/readonly/vendor/firmware
    ln -s /mnt/vendor/persist/hlos_rfs/shared /vendor/rfs/msm/mpss/hlos
    ln -s /mnt/vendor/persist/rfs/shared /vendor/rfs/msm/mpss/shared
    ln -s /mnt/vendor/persist/rfs/msm/mpss /vendor/rfs/msm/mpss/readwrite
    ln -s /data/vendor/tombstones/rfs/modem /vendor/rfs/msm/mpss/ramdumps
    echo 'Raphael WLAN runtime: standalone recovery (no installed vendor)'
fi

if [ "$runtime" = ramdisk ] || [ "$runtime" = standalone ]; then
    system=/system
    linker=/system/bin/linker64
    system_lib=/system/lib64
    vendor_lib=/vendor/lib64:$system_lib
    vndservicemanager=/system/bin/vndservicemanager
    echo 'Raphael WLAN runtime: recovery ramdisk'
else
    system=/system_root/system
    has_radio_runtime() {
        [ -x "$system/bin/servicemanager" ] && [ -x "$system/bin/hwservicemanager" ] &&
        [ -x "$system/apex/com.android.runtime/bin/linker64" ] &&
        [ -d "$system/apex/com.android.vndk.current/lib64" ] && [ -d "$system/etc" ] && [ -d "$system/lib64" ]
    }
    property_from() {
        awk -F= -v name="$1" '$1 == name { print $2; exit }' "$2"
    }
    if ! awk '$2 == "/system_root" { found=1 } END { exit !found }' /proc/mounts; then
        mkdir -p /system_root
        mount -t ext4 -o ro,noload,nosuid,nodev /dev/block/bootdevice/by-name/system /system_root || :
    fi
    if ! has_radio_runtime; then
        if [ "$#" != 3 ]; then
            echo 'The system partition has no Raphael WLAN runtime' >&2
            exit 1
        fi
        mkdir "$base/old-system"
        old_system_node=$(losetup -r -s -f -o "$2" -S "$3" "$1")
        mount -t ext4 -o ro,noload,nosuid,nodev "$old_system_node" "$base/old-system"
        old_system_mounted=1
        system="$base/old-system/system"
        has_radio_runtime || { echo 'The old MIUI system has no Raphael WLAN runtime' >&2; exit 1; }
        vendor_build=$(property_from ro.vendor.build.fingerprint /vendor/build.prop)
        case "$vendor_build" in
            Xiaomi/raphael/raphael:11/*) ;;
            *) echo 'The old WLAN runtime requires its MIUI Android 11 vendor' >&2; exit 1 ;;
        esac
        test "$(property_from ro.system.build.fingerprint "$system/build.prop")" = "$vendor_build" || {
            echo 'The old WLAN runtime and current vendor builds differ' >&2; exit 1;
        }
        echo 'Raphael WLAN runtime: old MIUI system in vendor (read-only)'
    fi
    mount -t tmpfs -o mode=0755 tmpfs /apex
    mkdir /apex/com.android.runtime /apex/com.android.vndk.v30
    mount --bind "$system/apex/com.android.runtime" /apex/com.android.runtime
    mount --bind "$system/apex/com.android.vndk.current" /apex/com.android.vndk.v30
    mount --bind "$system/lib64" /system/lib64
    mount --bind "$system/etc" /system/etc
    if [ "$#" = 3 ] && [ ! -s /system/etc/selinux/plat_hwservice_contexts ]; then
        mount -t tmpfs -o mode=0755,nosuid,nodev,noexec tmpfs /system/etc/selinux
        printf '%s\n' \
            'android.hidl.base::IBase u:object_r:hidl_base_hwservice:s0' \
            'android.hidl.manager::IServiceManager u:object_r:hidl_manager_hwservice:s0' \
            'android.hidl.token::ITokenManager u:object_r:hidl_token_hwservice:s0' \
            > /system/etc/selinux/plat_hwservice_contexts
        chmod 0644 /system/etc/selinux/plat_hwservice_contexts
    fi
    linker=/apex/com.android.runtime/bin/linker64
    system_lib=/apex/com.android.runtime/lib64/bionic:/system/lib64:/system/lib64/bootstrap
    vendor_lib=/vendor/lib64:/apex/com.android.vndk.v30/lib64:$system_lib
    vndservicemanager=/vendor/bin/vndservicemanager

fi

mount -t tmpfs -o mode=0755,size=32m,nosuid,nodev,noexec tmpfs /data
mkdir -p /mnt/vendor/persist /data/vendor/wifi/wlan_logs /data/vendor/pddump /data/vendor/tombstones/rfs/modem
mount -t ext4 -o ro,noload,nosuid,nodev,noexec /dev/block/bootdevice/by-name/persist /mnt/vendor/persist
test -r /vendor/rfs/msm/mpss/readonly/firmware/image/wlanmdsp.mbn
start() {
    lib=$1
    program=$2
    shift 2
    LD_LIBRARY_PATH="$lib" "$linker" "$program" "$@" &
    children="$children $!"
}
start "$system_lib" "$system/bin/servicemanager"
start "$system_lib" "$system/bin/hwservicemanager"
start "$vendor_lib" "$vndservicemanager" /dev/vndbinder
start "$vendor_lib" /vendor/bin/qrtr-ns -f

# Preparing the modem's writable partitions takes about as long as the
# service managers need to become ready, so do it while they initialize
# instead of waiting for a fixed second first.
mkdir -p "$base/rmt-dev/bootdevice/by-name"
ln -s bootdevice/by-name "$base/rmt-dev/by-name"
for name in modemst1 modemst2 fsg fsc; do
    source=/dev/block/bootdevice/by-name/$name
    test -b "$source"
    size=$(blockdev --getsize64 "$source")
    test "$size" -gt 0 && test "$size" -le 8388608
    copy=/data/$name
    dd if="$source" of="$copy" bs=64k status=none
    loop=$(losetup -s -f "$copy")
    loops="$loops $loop"
    rm "$copy"
    set -- $(stat -c '%t %T' "$loop")
    mknod "$base/rmt-dev/bootdevice/by-name/$name" b "$((0x$1))" "$((0x$2))"
done
check_children() {
    for child in $children; do
        if ! kill -0 "$child" 2>/dev/null; then
            echo "Stock radio service (PID $child) exited"
            return 1
        fi
    done
}
check_children
start "$vendor_lib" /vendor/bin/pd-mapper
start "$vendor_lib" /vendor/bin/tftp_server
# Hide real block devices from rmt_storage, even though its inputs are RAM copies.
/system/bin/unshare -m /system/bin/sh -c '
    mount --bind "$1" /dev/block || exit
    export LD_LIBRARY_PATH="$2"
    shift 2
    exec "$@"
' rmt "$base/rmt-dev" "$vendor_lib" "$linker" /vendor/bin/rmt_storage &
children="$children $!"
sleep 0.25
# Stock ipa_fws.rc starts IPA before the modem. ICNSS can report FW ready
# without IPA, but the factory WLAN module fails its probe in that state.
test -c /dev/ipa
printf 1 > /dev/ipa
firmware_started_at=$(cut -d " " -f1 /proc/uptime)
start "$vendor_lib" /vendor/bin/pm-service
stamp 'Started modem firmware service'
sleep 1
start "$vendor_lib" /vendor/bin/pm-proxy
start "$vendor_lib" /vendor/bin/cnss-daemon -n -l

read -r uptime idle < /proc/uptime
deadline=$((${uptime%%.*} + 26))
while :; do
    read -r uptime idle < /proc/uptime
    [ "${uptime%%.*}" -lt "$deadline" ] || break
    check_children
    if [ "$wlan_control" = builtin ]; then
        # QRTR service 69 appears before ICNSS has loaded the board data.
        # An early ON can return success without starting the built-in driver.
        # Ignore ready messages left behind by earlier Wi-Fi sessions.
        if [ "$requested" = 0 ] && [ -c /dev/wlan ] && dmesg | awk -v start="$firmware_started_at" '
            /icnss: WLAN FW is ready/ {
                t=$0
                sub(/^\[ */, "", t)
                if (t+0 >= start) found=1
            }
            END { exit !found }
        '; then
            requested=1
            wlan_command ON
            stamp 'Requested WLAN driver start after ICNSS firmware ready'
        fi
        if [ "$requested" = 1 ] && [ -d /sys/class/net/wlan0 ]; then
            touch "$ready"
            break
        fi
    else
        services=$(LD_LIBRARY_PATH="$vendor_lib" "$linker" /vendor/bin/qrtr-lookup)
        if printf '%s\n' "$services" | awk '$1 == 69 { found=1 } END { exit !found }' && [ -d /sys/class/net/wlan0 ]; then
            touch "$ready"
            break
        fi
    fi
    sleep 0.2
done
test -f "$ready" || { echo 'WLFW did not bring up wlan0'; exit 1; }
stamp 'wlan0 ready'
while :; do
    check_children
    sleep 1 &
    wait $!
done
