# BenchLab shell integration for bash (3.2 and newer).
#
# BenchLab starts bash as `bash --rcfile <this file> -i`. This file first loads
# the startup files bash would have read on its own, then installs prompt
# hooks that report the working directory (OSC 7) and mark prompts and
# commands (OSC 133 A/B/C/D). The user's prompt, PROMPT_COMMAND, `$?` and
# `$_` are left exactly as they were.

# -- 1. The user's own startup files ------------------------------------------

if [ -n "${BENCHLAB_BASH_LOGIN-}" ]; then
    # Login shell semantics (`bash -l`): /etc/profile, then the first of
    # ~/.bash_profile, ~/.bash_login and ~/.profile.
    builtin unset BENCHLAB_BASH_LOGIN
    if [ -r /etc/profile ]; then
        builtin source /etc/profile
    fi
    if [ -r ~/.bash_profile ]; then
        builtin source ~/.bash_profile
    elif [ -r ~/.bash_login ]; then
        builtin source ~/.bash_login
    elif [ -r ~/.profile ]; then
        builtin source ~/.profile
    fi
else
    # Interactive non-login shell: ~/.bashrc. (The system-wide bashrc, where
    # bash is built with one, has already been read by bash itself.)
    builtin unset BENCHLAB_BASH_LOGIN
    if [ -r ~/.bashrc ]; then
        builtin source ~/.bashrc
    fi
fi

# -- 2. Prompt hooks ----------------------------------------------------------

if [[ $- == *i* && -z ${__benchlab_installed-} ]] &&
    ((BASH_VERSINFO[0] > 3 || (BASH_VERSINFO[0] == 3 && BASH_VERSINFO[1] >= 1))); then
    __benchlab_installed=1
    # A command line is executing (133;C was sent, 133;D is owed).
    __benchlab_running=
    # Command to add to the history at the first prompt (see section 3).
    __benchlab_history=
    # Cache of the last reported directory and its file:// URL.
    __benchlab_cwd=
    __benchlab_cwd_url=
    # Always empty; lets PS0 run an assignment while expanding to nothing.
    __benchlab_empty=
    __benchlab_mark_b='\[\e]133;B\a\]'

    # Percent-encode $1 into __benchlab_encoded, byte by byte. The C locale is
    # scoped to this function by `local`.
    __benchlab_urlencode() {
        builtin local LC_ALL=C
        builtin local text="$1" i char hex
        __benchlab_encoded=
        for ((i = 0; i < ${#text}; i++)); do
            char=${text:i:1}
            case $char in
            [a-zA-Z0-9/._~-])
                __benchlab_encoded+=$char
                ;;
            *)
                # Bytes above 127 print sign-extended; keep the last two digits.
                builtin printf -v hex '%02X' "'$char"
                __benchlab_encoded+=%${hex: -2}
                ;;
            esac
        done
    }

    # Report the working directory: OSC 7 ; file://host/path.
    __benchlab_report_cwd() {
        if [[ ${PWD-} != "$__benchlab_cwd" || -z $__benchlab_cwd_url ]]; then
            builtin local dir="${PWD-}"
            __benchlab_cwd=$dir
            case ${OSTYPE-} in
            msys* | cygwin*)
                # Git Bash / MSYS2: report the Windows path (C:/Users/me).
                dir=$(cygpath -m -- "$dir" 2>/dev/null) || dir=$__benchlab_cwd
                ;;
            esac
            if [[ $dir != /* ]]; then
                dir=/$dir
            fi
            __benchlab_urlencode "$dir"
            __benchlab_cwd_url=file://${HOSTNAME-}$__benchlab_encoded
        fi
        builtin printf '\033]7;%s\a' "$__benchlab_cwd_url"
    }

    # First PROMPT_COMMAND entry: close the previous command, open the prompt.
    __benchlab_precmd() {
        builtin local status=$?
        if [[ -n $__benchlab_running ]]; then
            __benchlab_running=
            builtin printf '\033]133;D;%s\a' "$status"
        fi
        if [[ -n $__benchlab_history ]]; then
            builtin history -s -- "$__benchlab_history"
            __benchlab_history=
        fi
        __benchlab_report_cwd
        builtin printf '\033]133;A\a'
        builtin return "$status"
    }

    # Last PROMPT_COMMAND entry: runs after prompt themes have rebuilt PS1, so
    # the end-of-prompt mark survives them.
    __benchlab_prompt_end() {
        builtin local status=$?
        PS1=${PS1-}
        PS1=${PS1//"$__benchlab_mark_b"/}$__benchlab_mark_b
        if [[ -n $__benchlab_ps0 ]]; then
            # Keep our mark at the front of PS0, whatever was done to PS0.
            PS0=${PS0-}
            PS0=${PS0//"$__benchlab_ps0"/}
            PS0=${PS0//"$__benchlab_ps0_mark"/}
            if builtin shopt -q promptvars; then
                PS0=$__benchlab_ps0$PS0
            else
                # Without promptvars PS0 can't set the flag: send the bare
                # mark and report a finished command at every prompt.
                PS0=$__benchlab_ps0_mark$PS0
                __benchlab_running=1
            fi
        fi
        __benchlab_armed=1
        builtin return "$status"
    }

    if ((BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4))); then
        # bash 4.4+: PS0 is printed after a command line is read and before
        # it runs. The substring expansion yields nothing; its offset sets
        # the "running" flag in the shell itself (no subshell).
        __benchlab_ps0_mark='\e]133;C\a'
        __benchlab_ps0=$__benchlab_ps0_mark'${__benchlab_empty:$((__benchlab_running=1,0)):0}'
    else
        # Older bash (macOS ships 3.2): a DEBUG trap, fired before the first
        # command of each command line. An existing trap keeps working.
        __benchlab_ps0=
        __benchlab_armed=
        __benchlab_debug_prev=

        # Return $1 as the status, leaving $2 as `$_`.
        __benchlab_return() {
            builtin return "$1"
        }

        __benchlab_debug() {
            # $1: the `$_` of the command line, which this trap must not clobber.
            if [[ -n $__benchlab_armed && ${#FUNCNAME[@]} -eq 1 && -z ${COMP_LINE-} && -z ${READLINE_POINT-} &&
                ${PROMPT_COMMAND-} != *"$BASH_COMMAND"* ]]; then
                __benchlab_armed=
                __benchlab_running=1
                builtin printf '\033]133;C\a'
            fi
            builtin local status=0
            # Chain to the trap that was installed before ours, except for our
            # own PROMPT_COMMAND entries, which it would not have seen.
            if [[ -n $__benchlab_debug_prev && $BASH_COMMAND != __benchlab_precmd && $BASH_COMMAND != __benchlab_prompt_end ]]; then
                __benchlab_return 0 "$1"
                builtin eval "$__benchlab_debug_prev"
                status=$?
            fi
            __benchlab_return "$status" "$1"
        }

        # Installed here, at top level: bash 3.2 hides the DEBUG trap from
        # functions and discards one set inside a function.
        __benchlab_debug_prev=$(builtin trap -p DEBUG)
        if [[ -n $__benchlab_debug_prev ]]; then
            # `trap -p` prints a re-readable `trap -- '<command>' DEBUG`.
            builtin eval "__benchlab_words=($__benchlab_debug_prev)"
            __benchlab_debug_prev=${__benchlab_words[2]-}
            builtin unset __benchlab_words
        fi
        builtin trap '__benchlab_debug "$_"' DEBUG
    fi

    # Run first (to see the command's `$?`) and last (after themes set PS1).
    if [[ $(builtin declare -p PROMPT_COMMAND 2>/dev/null) == "declare -a"* ]]; then
        PROMPT_COMMAND=(__benchlab_precmd "${PROMPT_COMMAND[@]}" __benchlab_prompt_end)
    else
        PROMPT_COMMAND=__benchlab_precmd${PROMPT_COMMAND:+$'\n'$PROMPT_COMMAND}$'\n'__benchlab_prompt_end
    fi
fi

# -- Privacy terminals ---------------------------------------------------------

# A BenchLab privacy tab keeps no history file, even when the user's rc files set
# HISTFILE again after BenchLab emptied it.
if [[ -n ${BENCHLAB_PRIVATE-} ]]; then
    builtin unset HISTFILE
fi

# -- 3. Initial command -------------------------------------------------------

# BenchLab passes a command to run at startup (e.g. a task) in BENCHLAB_INIT_COMMAND.
# It runs here, at top level, as the last thing before the first prompt; the
# first prompt then reports its exit status like any other command's.
if [[ -n ${BENCHLAB_INIT_COMMAND-} ]]; then
    __benchlab_init=$BENCHLAB_INIT_COMMAND
    builtin unset BENCHLAB_INIT_COMMAND
    if [[ -n ${__benchlab_installed-} ]]; then
        __benchlab_history=$__benchlab_init
        __benchlab_running=1
        builtin printf '\033]133;C\a'
    fi
    builtin eval "$__benchlab_init"
else
    builtin unset BENCHLAB_INIT_COMMAND
fi
