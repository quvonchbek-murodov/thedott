if [ -n "$THEDOTT_SOCKETS" ] && ! typeset -f ssh >/dev/null; then
  __thedott_is_login() {
    local destination=
    while [ $# -gt 0 ]; do
      case "$1" in
        -[BbcDEeFIiJLlmopPRSw]) [ $# -ge 2 ] || return 1; shift 2 ;;
        -*[fGNOQsTVW]*) return 1 ;;
        -*) shift ;;
        *) [ -z "$destination" ] || return 1; destination=$1; shift ;;
      esac
    done
    [ -n "$destination" ]
  }
  function ssh {
    if [ -t 0 ] && [ -t 1 ] && [ -r "$THEDOTT_REMOTE" ] && __thedott_is_login "$@"; then
      local name="$$-$RANDOM" words="$*"
      builtin printf '\e]7717;%s;ssh;%s;ssh %s\a' "$__thedott_scope" "$name" "${words//[[:cntrl:]]/ }"
      command ssh -t -o ControlMaster=auto -o "ControlPath=$THEDOTT_SOCKETS/$name" -o ControlPersist=30 \
        "$@" "$(command cat "$THEDOTT_REMOTE")"
    else
      command ssh "$@"
    fi
  }
fi
