#!/usr/bin/env sh
# check-ffmpeg-buildconf.sh: report license taint in linked FFmpeg.
# Use: run from the repo root in CI or in a dev shell.
# Inputs: one optional flag `--enforce`.
# Env needs: `ffmpeg` on PATH. The script reads `ffmpeg -buildconf`.
# The script prints CLEAN or TAINTED plus the flags behind the verdict.
# TAINTED means `--enable-gpl` or `--enable-nonfree` is present.
# Report mode always exits 0 on a verdict. Enforce mode exits 1 on TAINTED.

set -eu

ENFORCE=0
if [ "${1:-}" = "--enforce" ]
then
  ENFORCE=1
elif [ "${1:-}" != "" ]
then
  echo "usage: check-ffmpeg-buildconf.sh [--enforce]"
  exit 2
fi

BUILDCONF=""
if command -v ffmpeg >/dev/null 2>&1
then
  BUILDCONF="$(ffmpeg -buildconf 2>/dev/null | tr ' ' '\n' || true)"
fi
if [ "$BUILDCONF" = "" ]
then
  echo "ERROR: empty buildconf from ffmpeg"
  exit 2
fi

GPL="$(printf '%s\n' "$BUILDCONF" | grep -E -- '--enable-gpl' || true)"
NONFREE="$(printf '%s\n' "$BUILDCONF" | grep -E -- '--enable-nonfree' || true)"
VERSION3="$(printf '%s\n' "$BUILDCONF" | grep -E -- '--enable-version3|--disable-version3' || true)"

echo "info: gpl flags: ${GPL:-off}"
echo "info: nonfree flags: ${NONFREE:-off}"
echo "info: version3 flags: ${VERSION3:-unknown}"

if [ "$GPL" != "" ] || [ "$NONFREE" != "" ]
then
  echo "TAINTED: linked FFmpeg carries GPL or nonfree flags"
  echo "dev builds with this FFmpeg stay local only"
  if [ "$ENFORCE" = "1" ]
  then
    exit 1
  fi
  exit 0
fi

echo "CLEAN: no --enable-gpl and no --enable-nonfree in buildconf"
exit 0
