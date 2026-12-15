# Copyright 2026 John Briscoe
# Distributed under the terms of the MIT License

EAPI=8

inherit acct-user

DESCRIPTION="User for the hostvane host metrics agent"
ACCT_USER_ID=-1
KEYWORDS="~amd64 ~arm64"
# The API token and TLS certificate live in the home directory.
ACCT_USER_HOME=/var/lib/hostvane
ACCT_USER_HOME_PERMS=0700
# video: GPU readings run nvidia-smi, which needs /dev/nvidiactl.
ACCT_USER_GROUPS=( hostvane video )

acct-user_add_deps
