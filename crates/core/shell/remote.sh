if [ ! -f "$HOME/.hushlogin" ]; then
  for f in /run/motd.dynamic /etc/motd; do [ -r "$f" ] && cat "$f"; done
fi
export COLORTERM=truecolor
SHELL="${SHELL:-/bin/sh}"
case "${SHELL##*/}" in
zsh)
  if d=$(mktemp -d "${TMPDIR:-/tmp}/thedott.XXXXXX") && cat > "$d/.zshenv" <<'THEDOTT_EOF'
{{zsh}}
THEDOTT_EOF
  then
    [ -n "$ZDOTDIR" ] && export THEDOTT_ZDOTDIR="$ZDOTDIR"
    export THEDOTT_TMP="$d" ZDOTDIR="$d"
  fi ;;
bash)
  if d=$(mktemp -d "${TMPDIR:-/tmp}/thedott.XXXXXX") && cat > "$d/bashrc" <<'THEDOTT_EOF'
{{bash}}
THEDOTT_EOF
  then
    export THEDOTT_TMP="$d"
    exec "$SHELL" --rcfile "$d/bashrc" -i
  fi ;;
esac
exec "$SHELL" -l
