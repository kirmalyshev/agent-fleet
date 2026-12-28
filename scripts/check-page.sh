#!/bin/sh
# check-page.sh <program>: a program that ships holds the board page built from web/, not the copy
# kept in git (#2006). It asks the built file: the program says which it embeds.
set -eu
if grep -aqF agent-fleet-page:spare "$1" || ! grep -aqF agent-fleet-page:built "$1"; then
    echo "$1 was not built with the board page of web/" >&2
    exit 1
fi
