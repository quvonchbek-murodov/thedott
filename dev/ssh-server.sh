#!/bin/sh
# Entry point of the development SSH server: creates the user, installs the key and starts sshd.
set -e
id "$SSH_USER" >/dev/null 2>&1 || adduser -D -s /bin/bash "$SSH_USER"
# "*" allows key login while leaving the account without a password.
echo "$SSH_USER:*" | chpasswd -e
home=$(getent passwd "$SSH_USER" | cut -d: -f6)
mkdir -p "$home/.ssh"
echo "$SSH_PUBLIC_KEY" > "$home/.ssh/authorized_keys"
chown -R "$SSH_USER" "$home/.ssh"
chmod 700 "$home/.ssh"
chmod 600 "$home/.ssh/authorized_keys"
ssh-keygen -A
exec /usr/sbin/sshd -D -e -o PasswordAuthentication=no
