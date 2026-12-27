#!/usr/bin/env bash
# Run on one isolated host per profile with both executables already staged.
set -euo pipefail
profile=${1:?profile}
candidate=${2:?path to extracted candidate}
root=${3:?new output root}
test ! -e "$root"
ulimit -n 4096
unset SCRAM_PROFILE SCRAM_BENCH_UPSTREAM_NAGLE SCRAM_BENCH_DOWNSTREAM_NAGLE
options=(--samples 5000 --interval 0.1 --arrival-seconds 30)
case "$profile" in
    detection|latency|resources|capacity) options+=(--model "${SCRAM_TEST_MODEL:?prepared model directory}") ;;
    storage) options+=(--storage-max 100000 --compare-reports "$candidate") ;;
esac
for trial in 1 2; do
    order=(original candidate)
    if [ "$trial" = 2 ]; then order=(candidate original); fi
    for build in "${order[@]}"; do
        binary=()
        if [ "$build" = candidate ]; then binary=(--binary "$candidate")
        elif [ "$profile" = transport ]; then continue
        fi
        python3 -B benchmarks/run.py "$profile" --out "$root/$trial-$build" "${binary[@]}" "${options[@]}"
    done
done
