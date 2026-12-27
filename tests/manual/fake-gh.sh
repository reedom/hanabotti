#!/bin/sh
# Stands in for `gh` in a trial run: answers for one pull request whose branch is `fix` in $TRIAL/origin.git.
# "unit" runs test.sh of that branch once $TRIAL/go exists. "build" takes 60 seconds. $TRIAL/extra names one more failing check.
set -eu
[ "$1 $2" = "api graphql" ] || { echo "fake gh: only api graphql" >&2; exit 1; }
head=$(git -C "$TRIAL/origin.git" rev-parse fix)
seen="$TRIAL/seen-$head"
[ -e "$seen" ] || date +%s > "$seen"

check() { # NAME STATUS CONCLUSION
  printf '{"__typename":"CheckRun","name":"%s","status":"%s","conclusion":"%s","detailsUrl":""}' "$1" "$2" "$3"
}

if [ -e "$TRIAL/go" ]; then
  tree=$(mktemp -d)
  git -C "$TRIAL/origin.git" archive fix | tar -x -C "$tree"
  if (cd "$tree" && sh test.sh) > /dev/null 2>&1; then unit=$(check unit COMPLETED SUCCESS); else unit=$(check unit COMPLETED FAILURE); fi
  rm -r "$tree"
else
  unit=$(check unit IN_PROGRESS "")
fi
if [ $(($(date +%s) - $(cat "$seen"))) -ge 60 ]; then build=$(check build COMPLETED SUCCESS); else build=$(check build IN_PROGRESS ""); fi
extra=""
if [ -e "$TRIAL/extra" ]; then extra=",$(check "$(cat "$TRIAL/extra")" COMPLETED FAILURE)"; fi

printf '{"data":{"p0":{"pullRequest":{"title":"Add two numbers","state":"OPEN","mergeable":"MERGEABLE","headRefOid":"%s","reviewDecision":null,"commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[%s,%s%s]}}}}]}}}}}\n' "$head" "$unit" "$build" "$extra"
