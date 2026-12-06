#!/bin/sh
# A release tag vX.Y.Z must name the version the workspace and the chart carry.
#   scripts/check-release.sh v0.2.0
set -eu
tag="${1:?usage: check-release.sh vX.Y.Z}"
case "$tag" in v[0-9]*) ;; *) echo "tag $tag is not vX.Y.Z"; exit 1 ;; esac
version="${tag#v}"
workspace=$(cargo metadata --no-deps --format-version 1 \
  | jq -r '.packages[] | select(.name == "unifi-operator") | .version')
chart=$(awk '$1 == "version:" {print $2}' charts/unifi-operator/Chart.yaml)
app=$(awk '$1 == "appVersion:" {gsub(/"/, "", $2); print $2}' charts/unifi-operator/Chart.yaml)
status=0
for pair in "workspace=$workspace" "chart version=$chart" "chart appVersion=$app"; do
  if [ "${pair#*=}" != "$version" ]; then
    echo "$tag names $version but ${pair%=*} is ${pair#*=}"; status=1
  fi
done
exit $status
