#!/usr/bin/env bash
# Checks that the installer gives the program folder its own protected ACL. The folder holds
# dsa-hostd.exe, which runs as LocalSystem, and setup.exe lets the user move the folder out of
# Program Files (for example to D:\DSA). Without a protected ACL the folder inherits its
# parent's, and a drive root lets every signed-in user replace the service's program.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
wxs="$root/subsystems/dsa/host/platform/windows/installer/dsa.wxs"

fail() {
    echo "fr19 install folder acl: $*" >&2
    exit 1
}

protected='D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)'

# fr19_install_folder_carries_a_protected_acl
# The ACL sits on the component that installs dsa-hostd.exe into INSTALLFOLDER, so every
# installation, upgrade and repair applies it.
component="$(awk '
    /<ComponentGroup Id="Service" Directory="INSTALLFOLDER">/ { group = 1 }
    group && /<Component Id="HostdExe"/ { inside = 1 }
    inside { print }
    inside && /<\/Component>/ { exit }
' "$wxs")"
[ -n "$component" ] || fail "the HostdExe component in the Service group (INSTALLFOLDER) was not found"
grep -q '<CreateFolder>' <<<"$component" \
    || fail "the HostdExe component does not set the program folder's ACL"
grep -qF "<PermissionEx Sddl=\"$protected\" />" <<<"$component" \
    || fail "the program folder's ACL is not protected, or lets more than SYSTEM and Administrators write"

# fr19_install_folder_acl_grants_no_write_to_users
# Whatever protected SDDL a CreateFolder gives a folder, users only read and run. (The
# service's own DACL is not a folder ACL and does not start with D:PAI.)
if grep -E '<PermissionEx Sddl="D:PAI' "$wxs" | grep -E ';;;(BU|AU|WD|IU)\)' | grep -vE '\(A;OICI;GRGX;;;(BU|AU|WD|IU)\)' >/dev/null; then
    fail "a folder ACL grants users more than read and run"
fi

# fr19_install_folders_grant_nothing_to_virtual_machines
# No VM opens DSA's images, disks or folders, so no folder ACL lets Hyper-V's virtual machines
# (NT VIRTUAL MACHINE\Virtual Machines) in.
if grep -E '<PermissionEx Sddl="D:PAI' "$wxs" | grep -q 'S-1-5-83-0'; then
    fail "a folder ACL still lets Hyper-V's virtual machines read DSA's files"
fi

echo "fr19 install folder acl: ok"
