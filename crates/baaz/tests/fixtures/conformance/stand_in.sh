#!/bin/sh
# The one executable every conformance stand-in starts from. A test links
# its fake CLI (`claude`, `codex`, `muse`, `agent`) here and writes the
# case's command beside the link as `<link>.plan.sh`, which this sources.
# A fresh executable per case would be assessed by macOS on its first run,
# one at a time, and that serialises a suite that runs cases in parallel.
. "$0.plan.sh"
