# The reader RAM disk, in the kernel's gen_init_cpio format for leaven's ramdisk tool.
# @WORK@, @TOP@ and @INIT@ are filled in by device/build.sh.
dir /dev 0755 0 0
nod /dev/console 0600 0 0 c 5 1
nod /dev/null 0666 0 0 c 1 3
dir /proc 0755 0 0
dir /sys 0755 0 0
dir /run 0755 0 0
dir /tmp 0755 0 0
dir /mnt 0755 0 0
dir /emmc 0755 0 0
dir /var 0755 0 0
dir /var/lock 0755 0 0
dir /etc 0755 0 0
dir /etc/dumbfw 0755 0 0
dir /usr 0755 0 0
dir /usr/sbin 0755 0 0
file /init @INIT@ 0755 0 0
file /usr/sbin/bread-model @WORK@/bread-model 0755 0 0
file /usr/sbin/fw_printenv @WORK@/fw_printenv 0755 0 0
slink /usr/sbin/fw_setenv fw_printenv 0777 0 0
file /etc/dumbfw/keymap.txt @TOP@/device/keymap.txt 0644 0 0
# Same redundant environment layout as leaven's recovery image.
file /etc/fw_env.config @TOP@/device/fw_env.config 0644 0 0
