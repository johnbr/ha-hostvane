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
# portage: package progress comes from /var/log/emerge.log. To leave it out,
# set ACCT_USER_HOSTVANE_GROUPS="hostvane video" in make.conf.
ACCT_USER_GROUPS=( hostvane portage video )

acct-user_add_deps
