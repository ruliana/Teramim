# Every test says how long it took, in a line "time SECONDS NAME";
# tests/slowest.py finds those lines in CI's logs.  For `.' (sh and bash):
# `lap NAME' prints the time since the last lap, or since this file was read.
lap_start=$(date +%s.%N)
lap() {
  lap_end=$(date +%s.%N)
  echo "$lap_start $lap_end" | awk -v name="$*" '{ printf "time %.1f %s\n", $2 - $1, name }'
  lap_start=$lap_end
}
