#!/usr/bin/env bash
# Source from a release worker with errexit enabled. Each worker must read
# the authority independently after checkout and any environment approval.
# The caller passes the observed name/date/main to the release validator.
release_ref_git() (
    for key in "${!GIT_@}"; do unset "$key"; done
    export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
    git --no-replace-objects -c core.fsmonitor=false "$@"
)

check_live_refs() {
    local version="$1" approved="$2"
    [[ "$GITHUB_REPOSITORY" == EffortlessMetrics/shipper &&
       "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$ ]] || {
        echo "::error::Expected the release repository and approved version" >&2
        exit 1
    }
    tag="v$version"
    if [[ "$GITHUB_EVENT_NAME" == push && "$GITHUB_REF_NAME" != "$tag" ]]; then
        echo "::error::Push tag differs from the approved version" >&2
        exit 1
    fi
    [[ -n "${GH_TOKEN:-}" ]] || {
        echo "::error::missing explicit read token for live refs" >&2
        exit 1
    }
    main_sha="$(gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/main" --jq '.object.sha')"
    tag_object="$(gh api "repos/$GITHUB_REPOSITORY/git/ref/tags/$tag" --jq '.object.sha')"
    unset GH_TOKEN
    [[ "$main_sha" =~ ^[0-9a-f]{40}$ ]] || {
        echo "::error::Expected a 40-character hexadecimal SHA for main" >&2
        exit 1
    }
    [[ "$main_sha" == "$approved" ]] || {
        echo "::error::release-authority main mismatch" >&2
        exit 1
    }
    # A fresh annotation on the same commit must not replace the one
    # observed at the gate or retained with a recovered checkpoint.
    local fetched peeled annotation
    fetched="$(release_ref_git rev-parse --verify "refs/tags/$tag")"
    peeled="$(release_ref_git rev-parse --verify "refs/tags/$tag^{commit}")"
    [[ "$tag_object" == "$fetched" && "$peeled" == "$approved" ]] || {
        echo "::error::Live tag differs from the fetched tag or approved commit" >&2
        exit 1
    }
    # Finalization checks the tag header and its immediate target too.
    # Peeling alone would also admit a lightweight ref, alias or nested tag.
    annotation="$(release_ref_git cat-file -p "$fetched" | sed -n '1,3p')"
    [[ "$annotation" == "$(printf 'object %s\ntype commit\ntag %s' "$approved" "$tag")" ]] || {
        echo "::error::Expected the named annotated release tag pointing directly to the approved commit" >&2
        exit 1
    }
    if [[ $# == 3 && "$tag_object" != "$3" ]]; then
        echo "::error::Tag object changed since release approval" >&2
        exit 1
    fi
    local observed
    observed="$(release_ref_git for-each-ref --format='%(objectname) %(creatordate:short)' "refs/tags/$tag")"
    tag_date="${observed#* }"
    [[ "$observed" == "$fetched $tag_date" && "$tag_date" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] || {
        echo "::error::Tag object changed while reading its date" >&2
        exit 1
    }
}
