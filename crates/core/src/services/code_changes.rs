use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::{fs, io, process, thread};

use crate::services::commit_history::{self, Commit};
use crate::services::shell_integration::quoted;
use crate::services::{FileError, SshConnection, env_files, review_hints, script, secrets};

/// The lines of changes are limited where they are read, and these are far less with the names of all files.
const LIMIT: usize = 64 * 1024 * 1024;
/// More files than this are only counted.
const MOST_FILES: usize = 20_000;
/// Longer lines are cut, since they are rarely written by hand.
const LINE_LIMIT: usize = 2000;

/// Finds `git` on this Mac. The one in `/usr/bin` is left out, because without Apple’s tools it asks to install them.
pub(crate) const FIND_GIT: &str = "for g in /opt/homebrew/bin /usr/local/bin /Library/Developer/CommandLineTools/usr/bin \
     /Applications/Xcode.app/Contents/Developer/usr/bin; do [ -x \"$g/git\" ] && PATH=\"$g:$PATH\" && found=1 && break; \
     done\n[ -n \"$found\" ] || { echo 'Git isn’t installed on this Mac.' >&2; exit 1; }\n";

/// How the folders for copies on this Mac begin. The number of the process that made one follows.
const COPIES: &str = "thedott.changes-";
/// Held for reading by all that use these folders.
static USING_COPIES: RwLock<()> = RwLock::new(());

/// Copies the state of all files into a store of its own, so that nothing in the repository changes: not the files,
/// not what is staged, and not the repository’s own objects. Sets `NEW` to that state.
const SNAPSHOT: &str = r#"
git=$(command -v git) || git=git
root=$("$git" rev-parse --show-toplevel) && cd -- "$root" || exit 1
dir=$("$git" rev-parse --git-dir) && common=$("$git" rev-parse --git-common-dir) || exit 1
dir=$(cd -- "$dir" && pwd) && objects=$(cd -- "$common/objects" && pwd) || exit 1
# Colons separate several, and older versions of git don’t know quotes.
case $objects in *:*) objects=\"$(printf '%s' "$objects" | sed 's/[\\"]/\\&/g')\" ;; esac
mkdir -p "$STORE/objects" && chmod 700 "$STORE" || exit 1
HEAD_NOW=$("$git" rev-parse -q --verify 'HEAD^{commit}') || HEAD_NOW=
rm -f "$STORE/index" "$STORE/index.lock"
# Its age tells git which files it has to look at again.
[ ! -f "$dir/index" ] || cp -p "$dir/index" "$STORE/index" || exit 1
export GIT_INDEX_FILE="$STORE/index" GIT_OBJECT_DIRECTORY="$STORE/objects" GIT_ALTERNATE_OBJECT_DIRECTORIES="$objects"
export GIT_LITERAL_PATHSPECS=1 GIT_OPTIONAL_LOCKS=0
own=$PATH
# Filters and hooks need the programs that the user has in a terminal. What a startup file leaves running must not hold
# this up.
use_own_path() {
  if [ ! -f "$STORE/path" ]; then
    ( unset GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_LITERAL_PATHSPECS GIT_OPTIONAL_LOCKS
      exec "${SHELL:-/bin/sh}" -ilc 'printf "\nthedott-path:%s\n" "$PATH"' ) < /dev/null > "$STORE/said" 2>/dev/null &
    shell=$! waited=0
    while [ "$waited" -lt 100 ] && kill -0 "$shell" 2>/dev/null; do sleep 0.1 2>/dev/null || sleep 1; waited=$((waited + 1)); done
    kill "$shell" 2>/dev/null
    sed -n 's/^thedott-path://p' "$STORE/said" | tail -n 1 > "$STORE/path"
  fi
  found=$(cat "$STORE/path")
  [ -z "$found" ] || own="$found:$PATH"
}
g() { PATH="$own" "$git" -c core.fsmonitor=false -c core.quotePath=false -c advice.addEmbeddedRepo=false -c core.safecrlf=false "$@"; }
# A list of paths with one on each line.
names() { tr '\n\0' '\001\n' | LC_ALL=C sort -u; }
# Git makes a file for each one it copies, which takes long for thousands. Where it can, it puts those into one file, as it
# does with large ones. Older versions would make one of these for each.
choose_threshold() {
  threshold=
  count=$(tr -cd '\0' < "$STORE/$1" | wc -c)
  before=$(cat "$STORE/$1-count" 2>/dev/null) || before=0
  printf '%s\n' "$((count))" > "$STORE/$1-count"
  # Most of them were there last time, and are copied already.
  [ "$count" -gt $((before + 500)) ] || return 0
  version=$("$git" version); version=${version#git version }; major=${version%%.*} minor=${version#*.}; minor=${minor%%.*}
  if [ "$major" -gt 2 ] || { [ "$major" -eq 2 ] && [ "$minor" -ge 40 ]; }; then threshold='-c core.bigFileThreshold=1'; fi
}
add_all() {
  rm -f "$STORE/index.lock"
  g diff-files -z --name-only --ignore-submodules=all > "$STORE/changed"
  choose_threshold changed
  # Files that can’t be read are left out, but if git gives up, others would be missing too.
  g $threshold add -u --ignore-errors .
  [ $? -lt 128 ] || return 1
  g ls-files -o --exclude-standard -z > "$STORE/found"
  choose_threshold found
  # Very large new files are most likely not code, and copying them would take long.
  xargs -0 sh -c 'for f do { [ -r "$f" ] || [ -L "$f" ]; } && printf "./%s\0" "$f"; done; :' sh \
    < "$STORE/found" > "$STORE/readable"
  xargs -0 sh -c '[ $# -eq 0 ] || find "$@" -prune -type f ! -size -16384 -print0' sh < "$STORE/readable" > "$STORE/large"
  xargs -0 sh -c '[ $# -eq 0 ] || find "$@" -prune \( -type l -o -type f -size -16384 \) -print0' sh < "$STORE/readable" |
    g $threshold update-index --add --remove -z --stdin
}
said=$(add_all 2>&1) || { use_own_path; said=$(add_all 2>&1); } || { printf '%s\n' "$said" >&2; exit 1; }
NEW=$(g write-tree) || exit 1
EMPTY=$(g hash-object -w -t tree /dev/null) || exit 1
"#;

/// Makes files as they are in another state. It can stop halfway, for example at a folder that can’t be written to, so
/// `AFTER` tells how the files are then, and `problem` what went wrong. Submodules are left alone.
const PUT_BACK: &str = r#"
list_changes() {
  # Versions of git before 1.8.5 don’t know small letters, which leave out a kind.
  g diff-tree -r -z --ignore-submodules=all --name-only --diff-filter=A "$@" > "$STORE/new" || return 1
  g diff-tree -r -z --ignore-submodules=all --name-only --diff-filter=DMT "$@" > "$STORE/old" || return 1
  ! g diff-tree -r --diff-filter=T "$@" | grep -Eq '^:(160000|[0-7]+ 160000)' ||
    { echo 'A file has become a repository of its own here, or the other way round. Change that by hand.' >&2; return 1; }
}
# To bring back a file, git deletes what stands in its place or where its folder was. That must not be more than was
# asked for.
check_folders() {
  names < "$STORE/new" > "$STORE/removed"
  {
    xargs -0 sh -c 'for f do
      if [ -L "$f" ] || [ ! -d "$f" ]; then :
      elif [ -e "$f/.git" ]; then printf "%s\0" "$f"
      else find "./$f" ! -type d -print0; fi
      while case $f in */*) ;; *) false ;; esac; do f=${f%/*}
      if [ -L "$f" ] || { [ -e "$f" ] && [ ! -d "$f" ]; }; then printf "%s\0" "$f"; fi; done; done' sh < "$STORE/old"
    # Through a link, files somewhere else would be deleted.
    xargs -0 sh -c 'for f do while case $f in */*) ;; *) false ;; esac; do f=${f%/*}
      [ ! -L "$f" ] || printf "%s\0" "$f"; done; done' sh < "$STORE/new"
  } | names | sed 's/^\.\///' > "$STORE/blocking" || return 1
  blocking=$(LC_ALL=C sort -u "$STORE/blocking" | LC_ALL=C comm -23 - "$STORE/removed" | head -n 1)
  [ -z "$blocking" ] || { printf '“%s” is where something else was before. Move that away first.\n' "$blocking" >&2; return 1; }
}
# Keeps only what is in both lists with -12, or only in the first one with -23. The second one has a line for each path.
pick() {
  names < "$STORE/$1" | LC_ALL=C comm "$3" - "$STORE/$2" | tr '\n\001' '\0\n' > "$STORE/left" && mv -f "$STORE/left" "$STORE/$1"
}
# Leaves out paths that lead to the same file as one in a list. On a Mac, `readme` and `README` do, and so do names with
# accents that are written in two ways. Only such names are looked at, because that takes long for thousands.
without_twins() {
  [ -s "$STORE/$1" ] || { cat; return; }
  names < "$STORE/$1" > "$STORE/keys"
  : > "$STORE/similar"
  names | LC_ALL=C awk -v similar="$STORE/similar" '
    function key(path) { path = tolower(path); gsub(/([a-z]*[^ -~]+)+/, "*", path); return path }
    NR == FNR { keys[key($0)]; next }
    key($0) in keys { print > similar; next }
    { print }' "$STORE/keys" - | tr '\n\001' '\0\n'
  [ -s "$STORE/similar" ] || return 0
  tr '\n\001' '\0\n' < "$STORE/similar" > "$STORE/similar.0"
  xargs -0 ls -di -- < "$STORE/$1" 2>/dev/null | awk '{ print $1 }' > "$STORE/numbers"
  xargs -0 sh -c 'numbers=$1; shift; for f do
    if [ -e "$f" ] || [ -L "$f" ]; then
      number=$(ls -di -- "$f"); number=${number#"${number%%[! ]*}"}
      ! grep -qx "${number%% *}" "$numbers" || continue
    fi
    printf "%s\0" "$f"; done' sh "$STORE/numbers" < "$STORE/similar.0"
}
# Leaves out paths where a folder is now, and those that lead through a link, because git gives up at them.
only_files() {
  xargs -0 sh -c 'for f do [ ! -d "$f" ] || [ -L "$f" ] || continue
    folder=$f; while case $folder in */*) ;; *) false ;; esac; do folder=${folder%/*}; [ ! -L "$folder" ] || continue 2; done
    printf "%s\0" "$f"; done' sh
}
# What went away together with the removed files, because its path led to the same file.
find_lost() {
  g diff-files -z --name-only --diff-filter=D --ignore-submodules=all | names | LC_ALL=C comm -23 - "$STORE/removed" |
    tr '\n\001' '\0\n' >> "$STORE/old"
}
put_back() {
  use_own_path
  problem= removed=
  # Without names, `checkout` would switch to another commit. On a Mac, git would write accents in the names in another way
  # than they may be in the repository.
  said=$([ ! -s "$STORE/new" ] || xargs -0 rm -f -- < "$STORE/new" 2>&1) && removed=yes && find_lost &&
    said=$([ ! -s "$STORE/old" ] || PATH="$own" xargs -0 "$git" -c core.fsmonitor=false -c core.precomposeunicode=false checkout -q "$1" -- < "$STORE/old" 2>&1) ||
    problem=$(printf '%s\nNot all files could be changed.\n' "$said" | grep . | head -n 1)
  # If git gave up here, `AFTER` would still hold files that are gone.
  if [ -n "$removed" ]; then g update-index --force-remove -z --stdin < "$STORE/new" 2>/dev/null
  else only_files < "$STORE/new" | g update-index --add --remove --replace -z --stdin 2>/dev/null; fi
  only_files < "$STORE/old" | g update-index --add --remove --replace -z --stdin 2>/dev/null
  AFTER=$(g write-tree) || exit 1
}
"#;

/// Notes which files aren’t in the state `NEW`, because git ignores them or they are very large.
const LIST_SKIPPED: &str = r#"
if g status --porcelain -z --no-renames --untracked-files=all --ignored=matching --ignore-submodules=all > "$STORE/said" 2>/dev/null; then
  tr '\n\0' '\001\n' < "$STORE/said" | LC_ALL=C sed -n 's/^[!?][!?] //p' | tr '\n\001' '\0\n' > "$STORE/skipped-$NEW"
else
  # Before version 2.16, git can’t leave out what is in ignored folders.
  { g ls-files -o -i --exclude-standard -z && g ls-files -o --exclude-standard -z; } > "$STORE/skipped-$NEW" || exit 1
fi
"#;

/// Takes the files out of `new` that were there in the state `BASE` too, but not in it. They look new if git doesn’t
/// ignore them any more, and would be deleted. The names of these are then in `spared`.
const SPARE_SKIPPED: &str = r#"
: > "$STORE/spared"
if [ -s "$STORE/skipped-$BASE" ]; then
  names < "$STORE/skipped-$BASE" > "$STORE/skipped"
  names < "$STORE/new" | LC_ALL=C awk -v spared="$STORE/spared" 'NR == FNR { skipped[$0]; next }
    { path = $0; is_skipped = path in skipped
      while (!is_skipped && match(path, /\/[^\/]*$/)) { path = substr(path, 1, RSTART - 1); is_skipped = (path "/") in skipped }
      if (is_skipped) print > spared; else print }' "$STORE/skipped" - | tr '\n\001' '\0\n' > "$STORE/left" || exit 1
  mv -f "$STORE/left" "$STORE/new" || exit 1
fi
"#;

/// Adds files to `NEW` that were there in the state `BASE` and still are, but that git ignores by now or that have become
/// very large.
const KEEP_EXISTING: &str = r#"
keep_existing() {
  g diff-tree -r -z --name-only --diff-filter=D "$BASE" "$NEW" -- "$@" > "$STORE/gone" &&
    g diff-tree -r -z --name-only --diff-filter=A "$BASE" "$NEW" > "$STORE/added" || return 1
  without_twins added < "$STORE/gone" |
    xargs -0 sh -c 'for f do { [ -e "$f" ] || [ -L "$f" ]; } && printf "./%s\0" "$f"; done; :' sh |
    xargs -0 sh -c '[ $# -eq 0 ] || find "$@" \( -type f -o -type l \) -print0' sh | only_files |
    xargs -0 sh -c 'for f do { [ -r "$f" ] || [ -L "$f" ]; } && printf "%s\0" "$f"; done; :' sh | g update-index --add -z --stdin && NEW=$(g write-tree)
}
"#;

/// Takes the files out of `new` and `old` whose contents aren’t in the state, so that they couldn’t be brought back: those
/// that can’t be read, and those that git was told to overlook, where nobody sees what was changed. Those that are left
/// out of a sparse checkout stay away. `left_alone` then says so for one of these.
const LEAVE_UNSEEN: &str = r#"
left_alone=
leave() {
  first=$(cat "$STORE/new" "$STORE/old" | names | LC_ALL=C comm -12 - "$STORE/unseen" | head -n 1)
  [ -n "$first" ] || return 0
  left_alone=$(printf "$1" "$first")
  pick new unseen -23 && pick old unseen -23
}
g ls-files -v -z | tr '\n\0' '\001\n' > "$STORE/marked"
{ LC_ALL=C sed -n 's/^[Ss] //p' "$STORE/marked" | tr '\n\001' '\0\n'
  LC_ALL=C sed -n 's/^[a-z] //p' "$STORE/marked" | tr '\n\001' '\0\n' |
    xargs -0 sh -c 'for f do { [ -e "$f" ] || [ -L "$f" ]; } && printf "%s\0" "$f"; done; :' sh; } | names > "$STORE/unseen"
leave 'Git was told to overlook “%s”, so it is left alone.' || exit 1
cat "$STORE/new" "$STORE/old" |
  xargs -0 sh -c 'for f do [ -L "$f" ] || [ ! -f "$f" ] || [ -r "$f" ] || printf "%s\0" "$f"; done' sh | names > "$STORE/unseen"
leave '“%s” can’t be read, so it is left alone.' || exit 1
if [ -z "$left_alone" ]; then
  first=$(g diff-tree -r "$BASE" "$NEW" -- "$@" | awk -F '\t' '/^:(160000 |[0-7]+ 160000 )/ { print $2; exit }')
  [ -z "$first" ] || left_alone="“$first” is a repository of its own, so it is left alone."
fi
"#;

/// Remembers in the folder `KEPT` what isn’t in the state and would be lost: how files really are if git changes them when
/// it takes them, such as line ends, who may read them, and what is staged.
const REMEMBER: &str = r#"
keep_raw() {
  cat "$STORE/new" "$STORE/old" | only_files |
    xargs -0 sh -c 'for f do [ -r "$f" ] && printf "./%s\0" "$f"; done; :' sh |
    xargs -0 sh -c '[ $# -eq 0 ] || find "$@" -prune -type f -print0' sh > "$STORE/files"
  xargs -0 sh -c '[ $# -eq 0 ] || find "$@" -prune ! -perm -004 -print0' sh < "$STORE/files" > "$KEPT/private"
  xargs -0 sh -c '[ $# -eq 0 ] || find "$@" -prune ! -perm -040 -print0' sh < "$KEPT/private" > "$KEPT/own"
  # Git can’t read names with a line end from a list, such as that of the icon of a folder on a Mac.
  names < "$STORE/files" | LC_ALL=C grep -v -e "$(printf '\001')" -e "$(printf '\r')\$" > "$KEPT/raw"
  g hash-object -w --no-filters --stdin-paths < "$KEPT/raw" > "$KEPT/hashes"
}
# The files of `raw` that are there now, each after the name of its contents.
list_raw() {
  tr '\n' '\0' < "$KEPT/raw" | only_files | xargs -0 sh -c 'for f do [ ! -f "$f" ] || printf "%s\n" "$f"; done' sh > "$STORE/there"
  g hash-object --no-filters --stdin-paths < "$STORE/there" > "$STORE/hashes" && paste -d ' ' "$STORE/hashes" "$STORE/there"
}
# What git leaves out may have changed since too, although the file is the same for it.
changed_raw() {
  list_raw > "$STORE/now" || return 1
  { paste -d ' ' "$KEPT/hashes" "$KEPT/raw"; cat "$KEPT/left"; } | LC_ALL=C sort -u > "$STORE/known"
  LC_ALL=C sort "$STORE/now" | LC_ALL=C comm -23 - "$STORE/known" | sed 's/^[^ ]* \.\///' | head -n 1
}
bring_back_raw() {
  [ -s "$KEPT/raw" ] || return 0
  g hash-object --no-filters --stdin-paths < "$KEPT/raw" > "$STORE/hashes" || return 1
  paste -d ' ' "$STORE/hashes" "$KEPT/hashes" "$KEPT/raw" | while IFS= read -r line; do
    now=${line%% *} line=${line#* }
    [ "$now" = "${line%% *}" ] || g cat-file blob "${line%% *}" > "${line#* }" || exit 1
  done
}
# Git makes all files so that others can read them, but this may be a key.
stay_private() {
  only_files < "$KEPT/private" | xargs -0 sh -c 'for f do [ ! -f "$f" ] || [ -L "$f" ] || chmod o-rwx "$f"; done' sh
  only_files < "$KEPT/own" | xargs -0 sh -c 'for f do [ ! -f "$f" ] || [ -L "$f" ] || chmod go-rwx "$f"; done' sh
}
zeros=$(printf %s "$EMPTY" | sed 's/./0/g')
# Runs something with the index of the repository, and again for a while if another git is busy with that.
staged() {
  waited=0
  until ( unset GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES; "$@" ) 2>/dev/null; do
    waited=$((waited + 1))
    [ "$waited" -lt 30 ] || return 1
    sleep 0.1 2>/dev/null || sleep 1
  done
}
# Git takes long to look for thousands of paths, so what it lists is compared with them here. In these lists, each entry
# has a line.
list_staged() { "$git" diff-index --cached -z --name-only "${HEAD_NOW:-$EMPTY}" | names; }
list_committed() { "$git" ls-tree -r -z "${HEAD_NOW:-$EMPTY}" | tr '\n\0' '\001\n' | entries "$KEPT/paths" | LC_ALL=C sort; }
entries() {
  LC_ALL=C awk 'NR == FNR { paths[$0]; next } substr($0, index($0, "\t") + 1) in paths' "$1" -
}
no_longer_staged() { LC_ALL=C sed "s/^/0 $zeros	/" "$1"; }
stage() { tr '\n\001' '\0\n' | "$git" update-index -z --index-info; }
# What was discarded would still be in the next commit.
unstage() {
  cat "$STORE/new" "$STORE/old" "$STORE/untracked" | names > "$STORE/touched"
  list_staged | LC_ALL=C comm -12 - "$STORE/touched" > "$KEPT/paths"
  [ -s "$KEPT/paths" ] || return 0
  # Git wouldn’t know any more what belongs to the merge.
  if [ -e "$dir/MERGE_HEAD" ] || [ -n "$("$git" ls-files -u | head -n 1)" ]; then
    : > "$KEPT/paths"; : > "$KEPT/merging"
    return 0
  fi
  "$git" ls-files -s -z | tr '\n\0' '\001\n' | entries "$KEPT/paths" > "$KEPT/staged"
  list_committed > "$KEPT/committed"
  { no_longer_staged "$KEPT/paths"; cat "$KEPT/committed"; } | stage
}
# Leaves out what was staged since, and what has another version in the last commit now.
stage_again() {
  [ -s "$KEPT/paths" ] || return 0
  { list_staged; list_committed | LC_ALL=C sort - "$KEPT/committed" | LC_ALL=C uniq -u | cut -f 2-; } |
    LC_ALL=C sort -u | LC_ALL=C comm -13 - "$KEPT/paths" > "$STORE/again"
  [ -s "$STORE/again" ] || return 0
  { no_longer_staged "$STORE/again"; entries "$STORE/again" < "$KEPT/staged"; } | stage
}
"#;

/// Commits the files listed in the store as they are in `STATE`. This is prepared in an index of its own, so that nothing
/// else gets in, not even what changes while hooks run, and so that the repository’s index only changes at the end.
const COMMIT: &str = r#"
if [ -e "$dir/MERGE_HEAD" ] || [ -e "$dir/CHERRY_PICK_HEAD" ] || [ -n "$(GIT_INDEX_FILE=$dir/index "$git" ls-files -u | head -n 1)" ]; then
  echo 'A merge isn’t finished here. Finish it in the terminal first.' >&2; exit 1
fi
[ ! -e "$dir/index.lock" ] || { echo 'Git is busy here. Try again in a moment.' >&2; exit 1; }
use_own_path
zeros=$(printf %s "$EMPTY" | sed 's/./0/g')
# Brings exactly the files in `gone` and `kept` to how they are in a state. Paths given to `git reset` would also mean
# everything in a folder of that name.
take() {
  { xargs -0 sh -c 'zeros=$1; shift; for f do printf "0 %s\t%s\0" "$zeros" "$f"; done' sh "$zeros" < "$STORE/gone"
    [ ! -s "$STORE/kept" ] || xargs -0 "$git" ls-tree -z "$1" -- < "$STORE/kept"; } | "$git" update-index -z --index-info
}

unset GIT_OBJECT_DIRECTORY GIT_OPTIONAL_LOCKS
export GIT_INDEX_FILE="$STORE/next" GIT_ALTERNATE_OBJECT_DIRECTORIES="$STORE/objects" GIT_TERMINAL_PROMPT=0
rm -f "$STORE/next" "$STORE/next.lock" "$STORE/aged.lock"
"$git" read-tree "${HEAD_NOW:---empty}" && take "$STATE" && next=$("$git" write-tree) || exit 1
cat "$STORE/gone" "$STORE/kept" | names > "$STORE/asked"
"$git" diff-tree -r -z --no-renames --name-only "${HEAD_NOW:-$EMPTY}" "$next" | names | cmp -s - "$STORE/asked" ||
  { echo 'A file and a folder with the same name have to be committed together.' >&2; exit 1; }
# This index doesn’t know the age of any file, so git would read all of them for the commit. The one of the snapshot does.
cp -p "$STORE/index" "$STORE/aged" && GIT_INDEX_FILE="$STORE/aged" "$git" read-tree --reset -i "$next" 2>/dev/null &&
  mv -f "$STORE/aged" "$STORE/next"
# Folders too, because git doesn’t write those that it finds in the store, and the repository would be broken without them.
{ printf '%s\n' "$next" && "$git" diff-tree -r -t --no-renames "${HEAD_NOW:-$EMPTY}" "$next"; } |
  awk 'NR == 1 { print; next } $2 != "000000" && $2 != "160000" { print $4 }' | sort -u > "$STORE/copied"
"$git" pack-objects -q --stdout < "$STORE/copied" > "$STORE/pack" || exit 1
unset GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_LITERAL_PATHSPECS
# Like `git fetch`, this keeps many together instead of making a file for each.
if [ "$(wc -l < "$STORE/copied")" -gt 100 ]; then "$git" index-pack --stdin < "$STORE/pack" > /dev/null
else "$git" unpack-objects -q < "$STORE/pack"; fi || exit 1
[ "$("$git" rev-parse -q --verify 'HEAD^{commit}')" = "$HEAD_NOW" ] ||
  { echo 'Something else was committed in the meantime. Look at the changes again.' >&2; exit 1; }
# Into a file, because a program that a hook leaves running would keep the output open.
PATH="$own" "$git" commit -q --message="$message" > "$STORE/said" 2>&1 || { cat "$STORE/said" >&2; exit 1; }
unset GIT_INDEX_FILE
export GIT_LITERAL_PATHSPECS=1
# Hooks may have committed more. Without this, it would look as if that had been taken back.
"$git" diff-tree -r -z --no-renames --name-only --diff-filter=D "${HEAD_NOW:-$EMPTY}" HEAD -- > "$STORE/gone"
"$git" diff-tree -r -z --no-renames --name-only --diff-filter=AMT "${HEAD_NOW:-$EMPTY}" HEAD -- > "$STORE/kept"
waited=0
until take HEAD 2>/dev/null; do
  waited=$((waited + 1))
  [ "$waited" -lt 30 ] || { echo 'This is committed, but git was too busy to update what is staged. Run “git reset” in the terminal.' >&2; exit 1; }
  sleep 0.1 2>/dev/null || sleep 1
done
"$git" update-index -q --refresh > /dev/null 2>&1
"$git" rev-parse --short HEAD
"#;

/// Defines how to list the files that differ between two states, and then their changed lines, with a command for git. More
/// than 1 MB of a file, or 6 MB of all, can’t be reviewed by hand and would take long to load from a server. The rest is only
/// counted, in a line that begins with `!`, as no other can. What comes before the first section of a file isn’t needed.
pub(super) const SHOW_CHANGES: &str = r#"
show_changes() {
  from=$1 to=$2; shift 2
  "$@" diff-tree -r -z -M --raw "$from" "$to" || return 1
  printf '\0'
  "$@" -c core.bigFileThreshold=16m diff-tree -r -z -M -p --no-ext-diff --no-textconv --no-color "$from" "$to" | limit_lines
}
limit_lines() {
  LC_ALL=C awk '
    function finish() { if (is_cut) print "!" added " " removed }
    /^diff --git / { finish(); size = added = removed = is_cut = is_inside = 0; print "diff --git "; next }
    /^@@ / { is_inside = 1 }
    !is_inside { next }
    !is_cut { size += length($0) + 1; is_cut = size > 1000000 || total + length($0) + 1 > 6000000 }
    is_cut { added += /^\+/; removed += /^-/; next }
    { total += length($0) + 1; print }
    END { finish() }'
}
"#;

/// Lists what the other worktrees of the repository have changed, without writing anything. For each: its name, the files
/// that its commits changed since it and the shown one had the same history, and those that aren’t committed there.
const ELSEWHERE: &str = r#"
export GIT_OPTIONAL_LOCKS=0 GIT_NO_LAZY_FETCH=1 GIT_ALLOW_PROTOCOL=
root=$(git rev-parse --show-toplevel) || exit 1
shown=$(git rev-parse -q --verify 'HEAD^{commit}')
list=$(git worktree list --porcelain -z 2>/dev/null | LC_ALL=C tr '\n\0' '\001\n')
# Before version 2.36, git doesn’t know `-z` here.
[ -n "$list" ] || list=$(git worktree list --porcelain) || exit 1
count=0
printf '%s\n\n' "$list" | while IFS= read -r line; do
  case $line in
    'worktree '*) path=$(printf '%sx' "${line#worktree }" | LC_ALL=C tr '\001' '\n'); path=${path%x} branch= ;;
    'branch refs/heads/'*) branch=${line#branch refs/heads/} ;;
    bare | prunable*) path= ;;
    '')
      # Without its own `.git`, git would look at a repository further up.
      [ -n "$path" ] && [ -e "$path/.git" ] && ! [ "$path" -ef "$root" ] || continue
      count=$((count + 1))
      [ "$count" -le 20 ] || break
      printf '%s\0' "${branch:-${path##*/}}"
      base=$(git -C "$path" merge-base "$shown" HEAD 2>/dev/null) &&
        git -C "$path" diff-tree -r -z --no-renames --name-only "$base" HEAD --
      printf '\0'
      git -C "$path" -c core.fsmonitor=false -c status.renames=false status --porcelain -z --untracked-files=all \
        --ignore-submodules=dirty
      printf '\0' ;;
  esac
done
"#;

/// What to compare the files with.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Base {
    LastCommit,
    /// Where this branch left the main one.
    Branch,
    /// An earlier state, by the name that `snapshot` returned.
    Snapshot(String),
    /// Not the files as they are now, but what the commit with this name changed.
    Commit(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    /// Says where the lines after it are.
    Section,
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedLine {
    pub kind: LineKind,
    pub old_number: Option<usize>,
    pub new_number: Option<usize>,
    pub text: String,
}

/// What a file holds after the changes, by the name that git gives to that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contents {
    /// Tells programs, links and repositories from other files. Only zeros if the file is gone.
    mode: String,
    name: String,
}

impl Contents {
    /// Whether the lines that differ from other contents can be shown.
    pub fn can_be_compared(&self, other: &Self) -> bool {
        let is_file = |contents: &Self| contents.mode.starts_with("10") || contents.mode.starts_with("12");
        is_file(self) && is_file(other) && self.name != other.name
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    /// From the top of the repository.
    pub path: String,
    pub old_path: Option<String>,
    pub kind: ChangeKind,
    pub contents: Contents,
    pub added: usize,
    pub removed: usize,
    /// The start of a line with a password or key that isn’t in `lines`, because these are cut.
    pub cut_secret: Option<String>,
    /// What is easily missed in it, such as tests that were skipped.
    pub hints: Vec<String>,
    /// Empty for a file that isn’t text.
    pub lines: Vec<ChangedLine>,
    /// There are more lines than these. They are only counted.
    pub is_cut: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    pub root: String,
    /// The name of the state that was compared with the base.
    pub state: String,
    /// The last commit at that time, or nothing if there was none.
    pub head: String,
    pub files: Vec<ChangedFile>,
    /// How many files have changed besides these.
    pub more: usize,
    /// New files that are left out because they are very large, or the first of them.
    pub too_large: Vec<String>,
}

impl Changes {
    /// Asks an agent for the reasons of what is easily missed in them, or `None` if nothing is.
    pub fn question(&self) -> Option<String> {
        review_hints::question(&self.files)
    }
}

/// How the files were before and after changes were discarded, by the names of these states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discarded {
    before: String,
    after: String,
    /// The folder with what isn’t in these states.
    kept: String,
    /// Whether something was staged in these files that may be older than the changes. It is staged again by `restore`.
    pub is_unstaged: bool,
    /// Why some of the changes are still there.
    pub problem: Option<String>,
}

/// The changes in the repository around a folder, on this Mac or on a server. Every call may block.
pub struct Repository {
    connection: Option<Arc<SshConnection>>,
    directory: String,
    /// Where copies are kept while this exists.
    store: Mutex<Option<String>>,
    /// Held while the other worktrees are looked at.
    looking_elsewhere: Mutex<()>,
}

impl Repository {
    pub fn new(connection: Option<Arc<SshConnection>>, directory: String) -> Self {
        Self { connection, directory, store: Mutex::new(None), looking_elsewhere: Mutex::new(()) }
    }

    pub fn directory(&self) -> &str {
        &self.directory
    }

    pub fn is_on(&self, connection: Option<&Arc<SshConnection>>) -> bool {
        match (&self.connection, connection) {
            (Some(own), Some(other)) => Arc::ptr_eq(own, other),
            (own, other) => own.is_none() && other.is_none(),
        }
    }

    /// The server it is on, or `None` for this Mac.
    pub fn server(&self) -> Option<String> {
        self.connection.as_ref().map(|connection| connection.host.summary())
    }

    fn run(&self, body: &str) -> Result<Vec<u8>, FileError> {
        // Ends before the copies on this Mac are removed. A panic leaves nothing half done here.
        let _using = self.connection.is_none().then(|| USING_COPIES.read().unwrap_or_else(PoisonError::into_inner));
        // One at a time, because they use the same store.
        let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        let connection = self.connection.as_deref();
        let find_git = if connection.is_none() { FIND_GIT } else { "" };
        let store = match &mut *store {
            Some(store) => store,
            None => {
                let make = match connection {
                    Some(_) => "mktemp -d \"${TMPDIR:-/tmp}/thedott.XXXXXX\"".into(),
                    None => {
                        let name = std::env::temp_dir().join(format!("{COPIES}{}.XXXXXX", process::id()));
                        format!("mktemp -d {}", quoted(&name.to_string_lossy()))
                    }
                };
                let made = script::run(connection, &make, 4096)?;
                let made = String::from_utf8(made).map_err(|_| FileError::Malformed)?.trim().to_string();
                if !made.starts_with('/') {
                    return Err(FileError::Malformed);
                }
                store.insert(made)
            }
        };
        let start =
            format!("{find_git}STORE={}\ncd -- {} || exit 1\n{SNAPSHOT}", quoted(store), quoted(&self.directory));
        script::run(connection, &(start + body), LIMIT)
    }

    /// Remembers the state of all files, and returns its name.
    pub fn snapshot(&self) -> Result<String, FileError> {
        let output = self.run(&format!("{LIST_SKIPPED}printf %s \"$NEW\""))?;
        String::from_utf8(output).ok().filter(|name| is_name(name)).ok_or(FileError::Malformed)
    }

    /// Runs a script that only reads what is committed, so it needs no copy of the files.
    fn read(&self, script: &str) -> Result<Vec<u8>, FileError> {
        let connection = self.connection.as_deref();
        let find_git = if connection.is_none() { FIND_GIT } else { "" };
        let start = format!("{find_git}export GIT_OPTIONAL_LOCKS=0\ncd -- {} || exit 1\n", quoted(&self.directory));
        script::run(connection, &(start + script), LIMIT)
    }

    /// The latest commits of the branch.
    pub fn history(&self, count: usize) -> Result<Vec<Commit>, FileError> {
        Ok(commit_history::parse(&self.read(&format!("COUNT={count}\n{}", commit_history::LIST))?))
    }

    pub fn changes(&self, base: &Base) -> Result<Changes, FileError> {
        if let Base::Commit(name) = base {
            if !is_name(name) {
                return Err(FileError::Malformed);
            }
            return parse(&self.read(&format!("{SHOW_CHANGES}COMMIT={name}\n{}", commit_history::SHOW))?);
        }
        // Compared with an earlier state, a file isn’t gone only because git ignores it now.
        let keep = if matches!(base, Base::Snapshot(_)) { "keep_existing 2>/dev/null\n" } else { "" };
        let body = format!(
            "{SHOW_CHANGES}{PUT_BACK}{KEEP_EXISTING}{}{keep}\
             tr '\\n\\0' '\\001\\n' < \"$STORE/large\" | sed 's/^\\.\\///' | head -n 20; printf '\\0'\n\
             printf '%s\\0%s\\0%s\\0' \"$root\" \"$NEW\" \"$HEAD_NOW\"\n\
             show_changes \"$BASE\" \"$NEW\" g",
            set_base(base)?
        );
        let output = self.run(&body)?;
        let end = output.iter().position(|byte| *byte == 0).ok_or(FileError::Malformed)?;
        let mut changes = parse(&output[end + 1..])?;
        changes.too_large = String::from_utf8_lossy(&output[..end]).lines().map(String::from).collect();
        env_files::mark_missing(&mut changes, self.connection.as_deref());
        Ok(changes)
    }

    /// How many files have changed since a snapshot, and how many lines were added and removed.
    pub fn count_since(&self, state: &str) -> Result<(usize, usize, usize), FileError> {
        let body = format!(
            "{PUT_BACK}{KEEP_EXISTING}{}keep_existing 2>/dev/null\n\
             g -c core.bigFileThreshold=16m diff-tree -r -M --numstat \"$BASE\" \"$NEW\" |\n\
             awk '{{ added += $1; removed += $2 }} END {{ print NR, added + 0, removed + 0 }}'",
            set_base(&Base::Snapshot(state.into()))?
        );
        let output = String::from_utf8_lossy(&self.run(&body)?).into_owned();
        let mut numbers = output.split_whitespace().map_while(|number| number.parse().ok());
        let mut next = || numbers.next().ok_or(FileError::Malformed);
        Ok((next()?, next()?, next()?))
    }

    /// What has changed in a file since it had these contents. They are among the copies if this has seen the file then, or
    /// in the repository if they were committed.
    pub fn changes_since(&self, contents: &Contents, file: &ChangedFile) -> Result<ChangedFile, FileError> {
        let (Contents { mode: old_mode, name: old }, Contents { mode, name: new }) = (contents, &file.contents);
        // The path is known already, so another one stands for it.
        let body = format!(
            "{SHOW_CHANGES}export GIT_NO_LAZY_FETCH=1 GIT_ALLOW_PROTOCOL=\n\
             g cat-file -e {old} 2>/dev/null && g cat-file -e {new} 2>/dev/null || \
             {{ echo 'What you read isn’t kept any more, so it can’t be compared.' >&2; exit 1; }}\n\
             printf '%s\\0%s\\0%s\\0:{old_mode} {mode} {old} {new} M\\0-\\0\\0' \"$root\" \"$NEW\" \"$HEAD_NOW\"\n\
             g -c core.bigFileThreshold=16m diff --no-ext-diff --no-textconv --no-color {old} {new} -- | limit_lines"
        );
        let since = parse(&self.run(&body)?)?.files.pop().ok_or(FileError::Malformed)?;
        Ok(ChangedFile { path: file.path.clone(), ..since })
    }

    /// The files that other worktrees of the repository have changed, each with the branches or folders of these. Nothing
    /// if that can’t be told, or if an earlier call is still busy, so that these don’t pile up on a slow server.
    pub fn changed_elsewhere(&self) -> Option<HashMap<String, Vec<String>>> {
        let _only = self.looking_elsewhere.try_lock().ok()?;
        let connection = self.connection.as_deref();
        let find_git = if connection.is_none() { FIND_GIT } else { "" };
        let script = format!("{find_git}cd -- {} || exit 1\n{ELSEWHERE}", quoted(&self.directory));
        Some(parse_elsewhere(&script::run(connection, &script, LIMIT).ok()?))
    }

    /// Puts files back to how they were in the base, or all of them if none are named.
    pub fn discard(&self, base: &Base, paths: &[&str]) -> Result<Discarded, FileError> {
        let paths: String = paths.iter().map(|path| format!(" {}", quoted(path))).collect();
        // For git, a name also stands for everything in a folder of that name, so the lists are checked again.
        let body = format!(
            "{PUT_BACK}{KEEP_EXISTING}{REMEMBER}{}set --{paths}\nkeep_existing \"$@\" || exit 1\n\
             list_changes \"$BASE\" \"$NEW\" -- \"$@\" || exit 1\n\
             if [ $# -gt 0 ]; then printf '%s\\0' \"$@\" | names > \"$STORE/asked\"\n\
             pick new asked -12 && pick old asked -12 || exit 1; fi\n\
             # These are as they were, but git was told to forget them.\n\
             cat \"$STORE/new\" \"$STORE/old\" | names > \"$STORE/touched\"\n\
             if [ $# -gt 0 ]; then pick gone asked -12 || exit 1; fi; pick gone touched -23 || exit 1\n\
             ( unset GIT_INDEX_FILE; list_staged ) > \"$STORE/staged\"\n\
             cp \"$STORE/gone\" \"$STORE/untracked\" && pick untracked staged -12 || exit 1\n\
             {SPARE_SKIPPED}{LEAVE_UNSEEN}\
             [ -s \"$STORE/new\" ] || [ -s \"$STORE/old\" ] || [ -s \"$STORE/untracked\" ] ||\n\
             {{ printf '%s\\n' \"${{left_alone:-There is nothing here that can be discarded.}}\" >&2; exit 1; }}\n\
             check_folders || exit 1\n\
             KEPT=$(mktemp -d \"$STORE/kept.XXXXXX\") || exit 1\n\
             keep_raw || {{ echo 'The files couldn’t be kept for an undo, so nothing was discarded.' >&2; exit 1; }}\n\
             put_back \"$BASE\"\nstay_private\nlist_raw > \"$KEPT/left\"\n\
             if [ -z \"$problem\" ] && {{ ! staged unstage || [ -e \"$KEPT/merging\" ]; }}; then\n\
             problem='The files are as before, but git still has some of the changes staged.'; fi\n\
             unstaged=; [ \"$BASE\" = \"$HEAD_NOW\" ] || [ ! -s \"$KEPT/paths\" ] || unstaged=yes\n\
             [ -n \"$problem\" ] || [ ! -s \"$STORE/spared\" ] || problem=$(printf \
             '“%s” was there before, but git didn’t keep track of it. It is left alone.' \"$(head -n 1 \"$STORE/spared\")\")\n\
             printf '%s\\0%s\\0%s\\0%s\\0%s' \"$NEW\" \"$AFTER\" \"$KEPT\" \"$unstaged\" \"${{problem:-$left_alone}}\"",
            set_base(base)?
        );
        let output = String::from_utf8_lossy(&self.run(&body)?).into_owned();
        let mut parts = output.splitn(5, '\0');
        let mut state = || parts.next().filter(|name| is_name(name)).map(String::from).ok_or(FileError::Malformed);
        let (before, after) = (state()?, state()?);
        let kept = parts.next().filter(|kept| kept.starts_with('/')).ok_or(FileError::Malformed)?.into();
        let is_unstaged = parts.next().is_some_and(|mark| !mark.is_empty());
        let problem = parts.next().map(str::trim).filter(|problem| !problem.is_empty()).map(String::from);
        Ok(Discarded { before, after, kept, is_unstaged, problem })
    }

    /// Brings back what was discarded. Refuses if one of these files has changed since, and leaves all others alone.
    pub fn restore(&self, discarded: &Discarded) -> Result<(), FileError> {
        let Discarded { before, after, kept, .. } = discarded;
        if !is_name(before) || !is_name(after) {
            return Err(FileError::Malformed);
        }
        // Where a file has given way to a folder, git takes only the files in that folder. An earlier try may have stopped
        // halfway, so some files can be as they were before already.
        let body = format!(
            "{PUT_BACK}{REMEMBER}KEPT={}\nlist_changes {before} {after} || exit 1\n\
             cat \"$STORE/new\" \"$STORE/old\" > \"$STORE/touched\"; names < \"$STORE/touched\" > \"$STORE/all\"\n\
             # Otherwise, what was changed since in files that git is told to overlook would be lost.\n\
             g ls-files -v -z | tr '\\n\\0' '\\001\\n' | LC_ALL=C sed -n 's/^[a-z] //p' | LC_ALL=C sort |\n\
             LC_ALL=C comm -12 - \"$STORE/all\" | tr '\\n\\001' '\\0\\n' |\n\
             g update-index --no-assume-unchanged -z --stdin || exit 1\n\
             g diff-tree -r -z --name-only --diff-filter=D {before} {after} > \"$STORE/gone\" || exit 1\n\
             names < \"$STORE/gone\" > \"$STORE/missing\"; cp \"$STORE/touched\" \"$STORE/there\"; pick there missing -23\n\
             {{ cat \"$STORE/there\"; without_twins there < \"$STORE/gone\"; }} | only_files |\n\
             g update-index --add --remove -z --stdin && NEW=$(g write-tree) || exit 1\n\
             changed() {{ [ ! -s \"$STORE/touched\" ] || xargs -0 \"$git\" diff-tree -r -z --name-only \"$1\" \"$NEW\" -- < \"$STORE/touched\" | names; }}\n\
             changed {before} > \"$STORE/changed-before\"\n\
             since=$(changed {after} | LC_ALL=C comm -12 - \"$STORE/changed-before\" | head -n 1)\n\
             [ -n \"$since\" ] || since=$(changed_raw) || exit 1\n\
             [ -z \"$since\" ] || {{ printf '“%s” has changed since then, so nothing was brought back.\\n' \
             \"$since\" >&2; exit 1; }}\n\
             check_folders || exit 1\n\
             put_back {before}\n[ -z \"$problem\" ] || {{ printf '%s\\n' \"$problem\" >&2; exit 1; }}\n\
             bring_back_raw || problem=yes\nstay_private\n\
             [ -z \"$problem\" ] || {{ echo 'Not all files could be brought back exactly.' >&2; exit 1; }}\n\
             staged stage_again ||\n\
             {{ echo 'The files are back, but git was too busy to stage them again.' >&2; exit 1; }}",
            quoted(kept)
        );
        self.run(&body).map(drop)
    }

    /// Commits files as they were in `changes`: `gone` are the paths that no longer exist, `kept` the others. Returns the
    /// short name of the commit. Refuses if something has changed since. What else is staged stays staged.
    pub fn commit(&self, changes: &Changes, gone: &[&str], kept: &[&str], message: &str) -> Result<String, FileError> {
        let (state, head) = (&changes.state, &changes.head);
        if !is_name(state) || !(head.is_empty() || is_name(head)) {
            return Err(FileError::Malformed);
        }
        if gone.iter().chain(kept).any(|path| path.contains(char::REPLACEMENT_CHARACTER)) {
            return Err(FileError::Message("A file name can’t be read here. Commit it in the terminal.".into()));
        }
        let list = |name: &str, paths: &[&str]| {
            // The shell of this Mac takes very long for thousands of words in one command.
            let commands = paths.chunks(100).map(|paths| {
                let paths: String = paths.iter().map(|path| format!(" {}", quoted(path))).collect();
                format!("printf '%s\\0'{paths} >> \"$STORE/{name}\" || exit 1\n")
            });
            format!(": > \"$STORE/{name}\" || exit 1\n{}", commands.collect::<String>())
        };
        let body = format!(
            "[ \"$HEAD_NOW\" = '{head}' ] || {{ echo 'The last commit is another one now. Look at the changes again.' >&2; exit 1; }}\n\
             {}{}since=$(cat \"$STORE/gone\" \"$STORE/kept\" | \
             xargs -0 \"$git\" -c core.quotePath=false diff-tree -r --name-only {state} \"$NEW\" --) || exit 1\n\
             [ -z \"$since\" ] || {{ printf '“%s” has changed since you looked at it.\\n' \
             \"$(printf '%s\\n' \"$since\" | head -n 1)\" >&2; exit 1; }}\n\
             STATE={state} message={}\n{COMMIT}",
            list("gone", gone),
            list("kept", kept),
            quoted(message)
        );
        let output = String::from_utf8_lossy(&self.run(&body)?).trim().to_string();
        Some(output).filter(|name| !name.is_empty()).ok_or(FileError::Malformed)
    }
}

/// Removes the copies on this Mac that a copy of the app left behind when it ended, and those of this one if it `is_ending`.
/// They may hold passwords. Blocks until done.
pub fn remove_old_copies(is_ending: bool) {
    // What is still being put back comes from there. Then the next start removes them.
    let unused = is_ending.then(|| USING_COPIES.try_write().ok()).flatten();
    let Ok(entries) = fs::read_dir(std::env::temp_dir()) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let owner = name.to_str().and_then(|name| name.strip_prefix(COPIES)?.split_once('.')?.0.parse().ok());
        let is_unused = |owner: u32| if owner == process::id() { unused.is_some() } else { !is_running(owner) };
        // A link isn’t a folder here, and not followed.
        if owner.is_some_and(is_unused) && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            // The system empties this folder from time to time in any case.
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn is_running(process: u32) -> bool {
    // Numbers below 1 stand for groups of processes.
    let Some(process) = i32::try_from(process).ok().filter(|process| *process > 0) else { return true };
    // SAFETY: signal 0 is never delivered. It only tells whether the process exists.
    let is_found = unsafe { libc::kill(process, 0) } == 0;
    is_found || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Removes the copies.
impl Drop for Repository {
    fn drop(&mut self) {
        let store = self.store.get_mut().unwrap_or_else(PoisonError::into_inner).take();
        let connection = self.connection.take();
        // On a thread of its own, because a server may take a while.
        thread::spawn(move || {
            if let Some(store) = store.filter(|store| store.contains("/thedott.")) {
                // The system empties this folder from time to time in any case.
                let _ = script::run(connection.as_deref(), &format!("rm -rf -- {}", quoted(&store)), 4096);
            }
            // This may have been the last one to use the login.
            if let Some(connection) = connection.and_then(Arc::into_inner) {
                connection.close();
            }
        });
    }
}

/// Whether this is the name git gives to a state, and so can’t be anything else in a script.
fn is_name(name: &str) -> bool {
    name.len() >= 40 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn set_base(base: &Base) -> Result<String, FileError> {
    Ok(match base {
        Base::LastCommit => "BASE=${HEAD_NOW:-$EMPTY}\n".into(),
        Base::Branch => "main=$(g symbolic-ref -q --short refs/remotes/origin/HEAD) || main=\n\
             for name in $main main master trunk develop; do\n\
             BASE=$(g merge-base HEAD \"$name\" 2>/dev/null) && break\ndone\n\
             [ -n \"$BASE\" ] || { echo 'There is no main branch to compare with.' >&2; exit 1; }\n"
            .into(),
        Base::Snapshot(name) if is_name(name) => format!("BASE={name}\n"),
        // What is committed isn’t a change that can be taken back here.
        Base::Snapshot(_) | Base::Commit(_) => return Err(FileError::Malformed),
    })
}

/// Reads the top folder, the name of the state, a list of files, an empty entry, and then the changed lines of the same files.
fn parse(output: &[u8]) -> Result<Changes, FileError> {
    let mut rest = output;
    let mut next = || {
        let end = rest.iter().position(|byte| *byte == 0)?;
        let entry = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 1..];
        Some(entry)
    };
    let malformed = || FileError::Malformed;
    let root = next().ok_or_else(malformed)?;
    let state = next().filter(|name| is_name(name)).ok_or_else(malformed)?;
    let head = next().ok_or_else(malformed)?;
    let mut files = Vec::new();
    // The file of each part of the lines.
    let mut parts = Vec::new();
    loop {
        let entry = next().ok_or_else(malformed)?;
        if entry.is_empty() {
            break;
        }
        let (contents, status) = contents(&entry).ok_or_else(malformed)?;
        let kind = match status {
            Some('A') => ChangeKind::Added,
            Some('D') => ChangeKind::Deleted,
            Some('R' | 'C') => ChangeKind::Renamed,
            _ => ChangeKind::Modified,
        };
        let first = next().ok_or_else(malformed)?;
        let (path, old_path) = match kind {
            ChangeKind::Renamed => (next().ok_or_else(malformed)?, Some(first)),
            _ => (first, None),
        };
        // A link that became a file is listed once, but shown as removed and added.
        parts.extend(std::iter::repeat_n(files.len(), if status == Some('T') { 2 } else { 1 }));
        files.push(ChangedFile {
            path,
            old_path,
            kind,
            contents,
            added: 0,
            removed: 0,
            cut_secret: None,
            hints: Vec::new(),
            lines: Vec::new(),
            is_cut: false,
        });
    }
    let more = files.len().saturating_sub(MOST_FILES);
    files.truncate(MOST_FILES);
    let patch = String::from_utf8_lossy(rest);
    let (mut parts, mut index) = (parts.into_iter(), None);
    let (mut old_left, mut new_left) = (0, 0);
    let (mut old_number, mut new_number) = (0, 0);
    for line in patch.split('\n') {
        // Inside a section, a line can look like anything, so the numbers say where it ends.
        if old_left == 0 && new_left == 0 && line.starts_with("diff --git ") {
            index = parts.next();
            continue;
        }
        let Some(file) = index.and_then(|index: usize| files.get_mut(index)) else { continue };
        if let Some(counts) = line.strip_prefix('!') {
            let (added, removed) = counts.split_once(' ').ok_or_else(malformed)?;
            file.added += added.parse::<usize>().unwrap_or_default();
            file.removed += removed.parse::<usize>().unwrap_or_default();
            file.is_cut = true;
            (old_left, new_left) = (0, 0);
            continue;
        }
        if old_left == 0 && new_left == 0 {
            if let Some((old, new, place)) = section(line) {
                (old_number, old_left) = old;
                (new_number, new_left) = new;
                let text = cut(place);
                file.lines.push(ChangedLine { kind: LineKind::Section, old_number: None, new_number: None, text });
            }
            continue;
        }
        let (kind, text) = match line.as_bytes().first() {
            Some(b'+') => (LineKind::Added, &line[1..]),
            Some(b'-') => (LineKind::Removed, &line[1..]),
            Some(b'\\') => continue,
            Some(_) => (LineKind::Context, line.get(1..).unwrap_or_default()),
            None => (LineKind::Context, ""),
        };
        if kind == LineKind::Added && text.len() > LINE_LIMIT && file.cut_secret.is_none() {
            file.cut_secret = secrets::first_place(text).map(|line| cut(&line));
        }
        let mut changed = ChangedLine { kind, old_number: None, new_number: None, text: cut(text) };
        if kind != LineKind::Added {
            changed.old_number = Some(old_number);
            old_number += 1;
            old_left = old_left.saturating_sub(1);
        }
        if kind != LineKind::Removed {
            changed.new_number = Some(new_number);
            new_number += 1;
            new_left = new_left.saturating_sub(1);
        }
        file.added += usize::from(kind == LineKind::Added);
        file.removed += usize::from(kind == LineKind::Removed);
        file.lines.push(changed);
    }
    for file in &mut files {
        file.hints = review_hints::hints(file);
    }
    Ok(Changes { root, state, head, files, more, too_large: Vec::new() })
}

/// Reads `:100644 100755 <old name> <new name> M`: what a file holds now, and the letter for what happened to it.
fn contents(entry: &str) -> Option<(Contents, Option<char>)> {
    let mut parts = entry.strip_prefix(':')?.split(' ').skip(1);
    let mode = parts.next().filter(|mode| mode.len() == 6 && mode.bytes().all(|byte| byte.is_ascii_digit()))?;
    let name = parts.nth(1).filter(|name| is_name(name))?;
    Some((Contents { mode: mode.into(), name: name.into() }, parts.next()?.chars().next()))
}

/// Reads for each worktree its name, the paths from its commits, an empty entry, what `git status` says, and an empty entry.
fn parse_elsewhere(output: &[u8]) -> HashMap<String, Vec<String>> {
    let mut files: HashMap<String, Vec<String>> = HashMap::new();
    let mut entries = output.split(|byte| *byte == 0).map(|entry| String::from_utf8_lossy(entry).into_owned());
    while let Some(name) = entries.next().filter(|name| !name.is_empty()) {
        let mut paths: HashSet<_> = entries.by_ref().take_while(|path| !path.is_empty()).collect();
        while let Some(entry) = entries.next().filter(|entry| !entry.is_empty()) {
            // Two letters and a space come before the path. The old one of a renamed file follows on its own.
            let (status, path) = entry.split_at_checked(3).unwrap_or_default();
            paths.insert(path.into());
            if status.contains(['R', 'C']) {
                paths.extend(entries.next());
            }
        }
        for path in paths {
            files.entry(path).or_default().push(name.clone());
        }
    }
    files
}

/// Reads `@@ -12,3 +14,5 @@ fn name()`: the first line and how many there are, before and after, and what follows.
#[expect(clippy::type_complexity, reason = "only used once")]
fn section(line: &str) -> Option<((usize, usize), (usize, usize), &str)> {
    let (ranges, place) = line.strip_prefix("@@ -")?.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |text: &str| {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    Some((range(old)?, range(new)?, place.trim()))
}

fn cut(line: &str) -> String {
    let line = line.trim_end_matches('\r').replace('\t', "    ");
    if line.chars().count() > LINE_LIMIT { line.chars().take(LINE_LIMIT).chain(['…']).collect() } else { line }
}
