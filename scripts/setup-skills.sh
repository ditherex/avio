#!/usr/bin/env bash
# setup-skills.sh — provision opencode skills (project + global) from git only.
# No npm/npx needed: every source is a git repo, cloned shallow and copied
# into OpenCode's discovered skill locations (see https://opencode.ai/v2/docs/skills/).
# Idempotent — safe to re-run any time; offline runs warn and keep existing installs.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

CACHE="${SKILLS_CACHE:-$HOME/.cache/avio-skills}"
PROJ_SKILLS=".opencode/skills"
GLOBAL_SKILLS="$HOME/.config/opencode/skills"

mkdir -p "$CACHE" "$PROJ_SKILLS" "$GLOBAL_SKILLS"

sync_repo() { # $1 = github path, $2 = cache name
    local url="https://github.com/$1.git" dest="$CACHE/$2"
    if [ -d "$dest/.git" ]; then
        echo "[setup-skills] pull $1…"
        git -C "$dest" pull --ff-only 2>/dev/null \
            || echo "[setup-skills] WARN: pull failed (offline or diverged); keeping existing checkout"
    else
        echo "[setup-skills] clone $1 (depth 1)…"
        git clone --depth 1 "$url" "$dest" 2>/dev/null \
            || { echo "[setup-skills] WARN: clone failed (offline); skipping $1"; return 1; }
    fi
}

# Copy one skills root: every immediate subdir holding SKILL.md becomes a skill.
# First writer wins the plain ID; later collisions get a <prefix>- namespaced ID.
install_root() { # $1 = source skills dir, $2 = id prefix, $3 = dest root
    local src="$1" prefix="$2" destroot="$3" d id dest
    for d in "$src"/*/; do
        [ -d "$d" ] || continue
        [ -f "$d/SKILL.md" ] || continue
        id="$(basename "$d")"
        case "$id" in TEMPLATE|README|template) continue ;; esac
        # Drop unloadable previous installs so they never shadow fresh content.
        if [ -e "$destroot/$prefix-$id" ] \
            && { [ ! -f "$destroot/$prefix-$id/SKILL.md" ] || [ ! -r "$destroot/$prefix-$id/SKILL.md" ]; }; then
            rm -rf "$destroot/$prefix-$id"
        fi
        dest="$destroot/$id"
        if [ -e "$dest" ]; then
            # Same content under another pack's vendored copy: skip, no dupes.
            if diff -rq "$dest" "$d" >/dev/null 2>&1; then
                echo "[setup-skills] SKIP identical: $src/$id (same as installed)"
                continue
            fi
            dest="$destroot/$prefix-$id"
        fi
        if [ -e "$dest" ]; then
            echo "[setup-skills] SKIP double-collision: $src/$id"
            continue
        fi
        rm -rf "$dest"
        cp -r "$d" "$dest"
    done
}

ACTION_SUBSET="m01-ownership m02-resource m03-mutability m04-zero-cost m05-type-driven m06-error-handling m07-concurrency m09-domain m10-performance m11-ecosystem m12-lifecycle m13-domain-error m14-mental-model m15-anti-pattern rust-call-graph rust-code-navigator rust-daily rust-deps-visualizer rust-learner rust-refactor-helper rust-router rust-skill-creator rust-symbol-analyzer rust-trait-explorer unsafe-checker coding-guidelines"

# --- Project skills (per-worktree; untracked files don't follow worktrees) ---
if sync_repo "leonardomso/rust-skills" "leonardomso-rust-skills"; then
    rm -rf "$PROJ_SKILLS/rust-skills"
    mkdir -p "$PROJ_SKILLS/rust-skills"
    cp "$CACHE/leonardomso-rust-skills/SKILL.md" "$PROJ_SKILLS/rust-skills/"
    cp -r "$CACHE/leonardomso-rust-skills/rules" "$CACHE/leonardomso-rust-skills/checks" "$PROJ_SKILLS/rust-skills/"
fi
if sync_repo "actionbook/rust-skills" "actionbook-rust-skills"; then
    for d in $ACTION_SUBSET; do
        if [ -f "$CACHE/actionbook-rust-skills/skills/$d/SKILL.md" ]; then
            rm -rf "$PROJ_SKILLS/$d"
            cp -r "$CACHE/actionbook-rust-skills/skills/$d" "$PROJ_SKILLS/"
        fi
    done
fi

# --- Global skills (shared across worktrees; -g equivalent) ---
sync_repo "anthropics/skills" "anthropics-skills" \
    && install_root "$CACHE/anthropics-skills/skills" "anth" "$GLOBAL_SKILLS"
sync_repo "obra/superpowers" "obra-superpowers" \
    && install_root "$CACHE/obra-superpowers/skills" "obra" "$GLOBAL_SKILLS"
sync_repo "vercel-labs/agent-skills" "vercel-agent-skills" \
    && install_root "$CACHE/vercel-agent-skills/skills" "vercel" "$GLOBAL_SKILLS"
sync_repo "SocketDev/skills" "socket-skills" \
    && install_root "$CACHE/socket-skills/skills" "socket" "$GLOBAL_SKILLS"
sync_repo "addyosmani/agent-skills" "addy-agent-skills" \
    && install_root "$CACHE/addy-agent-skills/skills" "addy" "$GLOBAL_SKILLS"
sync_repo "farmage/opencode-skills" "farmage-opencode-skills" \
    && install_root "$CACHE/farmage-opencode-skills/.opencode/skills" "farm" "$GLOBAL_SKILLS"
# Root-form skill (SKILL.md at repo top level, not under skills/)
if sync_repo "falentio/opencode-pstack" "opencode-pstack"; then
    install_root "$CACHE/opencode-pstack/skills" "pstack" "$GLOBAL_SKILLS"
    # poteto-mode routes these two by plain ID; pstack wins, incumbent kept aside.
    pstack_wins() { # $1 = skill id
        if [ -d "$GLOBAL_SKILLS/pstack-$1" ]; then
            rm -rf "$GLOBAL_SKILLS/reza-$1"
            mv "$GLOBAL_SKILLS/$1" "$GLOBAL_SKILLS/reza-$1"
            mv "$GLOBAL_SKILLS/pstack-$1" "$GLOBAL_SKILLS/$1"
            echo "[setup-skills] pstack owns '$1'; incumbent preserved as 'reza-$1'"
        fi
    }
    pstack_wins reflect
    pstack_wins tdd
    mkdir -p "$HOME/.config/opencode/agents"
    cp "$CACHE/opencode-pstack/agents/"*.md "$HOME/.config/opencode/agents/"
    echo "[setup-skills] pstack agents installed: $(ls "$HOME/.config/opencode/agents" | tr '\n' ' ')"
fi

# --- Prune unloadable skills (upstream repos ship dangling SKILL.md symlinks) ---
prune_broken() { # $1 = dest root
    local d n=0
    for d in "$1"/*/; do
        [ -d "$d" ] || continue
        if [ ! -f "$d/SKILL.md" ] || [ ! -r "$d/SKILL.md" ]; then
            rm -rf "$d"
            n=$((n + 1))
        fi
    done
    echo "[setup-skills] pruned $n unloadable skill(s) in $1"
}
prune_broken "$PROJ_SKILLS"
prune_broken "$GLOBAL_SKILLS"

# Root-form skill (SKILL.md at repo top level, not under skills/)
if sync_repo "danyuchn/asd-ste100-skill" "danyuchn-ste100"; then
    rm -rf "$GLOBAL_SKILLS/asd-ste100"
    mkdir -p "$GLOBAL_SKILLS/asd-ste100"
    cp "$CACHE/danyuchn-ste100/SKILL.md" "$GLOBAL_SKILLS/asd-ste100/"
    for sub in examples references scripts; do
        [ -d "$CACHE/danyuchn-ste100/$sub" ] && cp -r "$CACHE/danyuchn-ste100/$sub" "$GLOBAL_SKILLS/asd-ste100/"
    done
fi
if sync_repo "alirezarezvani/claude-skills" "reza-claude-skills"; then
    while IFS= read -r s; do
        install_root "$s" "reza" "$GLOBAL_SKILLS"
    done < <(find "$CACHE/reza-claude-skills" -maxdepth 2 -type d -name skills -not -path "*/.git/*")
    if [ -f "$CACHE/reza-claude-skills/loop-library/SKILL.md" ] && [ ! -e "$GLOBAL_SKILLS/loop-library" ] \
        && [ ! -e "$GLOBAL_SKILLS/reza-loop-library" ]; then
        cp -r "$CACHE/reza-claude-skills/loop-library" "$GLOBAL_SKILLS/reza-loop-library"
    fi
fi

# --- Project opencode.json (written once; never clobbers an existing config) ---
if [ ! -f "opencode.json" ] && [ ! -f "opencode.jsonc" ] && [ ! -f ".opencode/opencode.json" ] \
    && [ ! -f ".opencode/opencode.jsonc" ]; then
    cat > opencode.json <<'JSONEOF'
{
  "$schema": "https://opencode.ai/config.json",
  "skills": ["~/.config/opencode/skills"],
  "permissions": [{ "action": "skill", "resource": "*", "effect": "allow" }]
}
JSONEOF
    echo "[setup-skills] wrote default opencode.json (global skills source + skill allow)"
fi

echo "[setup-skills] project: $(ls "$PROJ_SKILLS" | wc -l) skills in $PROJ_SKILLS"
echo "[setup-skills] global:  $(ls "$GLOBAL_SKILLS" | wc -l) skills in $GLOBAL_SKILLS"
echo "[setup-skills] OK — invoke with @<skill-id>; new shells pick up new skills at session start"
