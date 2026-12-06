# Terax shell integration for zsh (interactive shells); see .zshenv.
#
# Loads the user's .zshrc with their ZDOTDIR restored, then installs precmd
# and preexec hooks that report the working directory (OSC 7) and mark
# prompts and commands (OSC 133 A/B/C/D). The functions are defined before
# the user's file is read so that the user's aliases cannot alter them.

# Percent-encode $1 into REPLY, byte by byte.
__terax_urlencode() {
    'builtin' 'emulate' '-L' 'zsh' '-o' 'extended_glob' '-o' 'no_multibyte'
    REPLY=${1//(#m)[^a-zA-Z0-9\/._~-]/%${(l:2::0:)$(( [##16] #MATCH ))}}
}

__terax_precmd() {
    'builtin' 'local' '-i' __terax_status=$?
    # `%{...%}` in PS1 only works with prompt_percent; check the user's setting
    # before `emulate` resets it locally.
    'builtin' 'local' '-i' __terax_percent=0
    if [[ -o prompt_percent ]]; then
        __terax_percent=1
    fi
    'builtin' 'emulate' '-L' 'zsh'

    # Some plugins call the precmd hooks from a widget to refresh the prompt;
    # nothing has finished and no new prompt starts then.
    if builtin zle; then
        builtin return 0
    fi

    if (( __terax_running )); then
        builtin print -n "\e]133;D;${__terax_status}\a"
    fi
    __terax_running=0

    if [[ -n $__terax_history ]]; then
        builtin print -sr -- $__terax_history
        __terax_history=
    fi

    if [[ $PWD != $__terax_cwd || -z $__terax_cwd_url ]]; then
        __terax_cwd=$PWD
        builtin local REPLY
        __terax_urlencode $PWD
        __terax_cwd_url=file://${HOST-}$REPLY
    fi
    builtin print -rn -- $'\e]7;'$__terax_cwd_url$'\a\e]133;A\a'

    # Mark the end of the prompt. This must happen after prompt themes have
    # set PS1, so stay the last precmd hook.
    if (( __terax_percent )); then
        PS1=${PS1//$__terax_mark_b}$__terax_mark_b
    fi
    if [[ ${precmd_functions[-1]-} != __terax_precmd ]]; then
        precmd_functions=(${precmd_functions:#__terax_precmd} __terax_precmd)
    fi
}

__terax_preexec() {
    'builtin' 'emulate' '-L' 'zsh'
    # Don't leave the mark in PS1 for themes that derive a new prompt from it.
    PS1=${PS1//$__terax_mark_b}
    builtin print -n '\e]133;C\a'
    __terax_running=1
}

# The user's .zshrc sets HISTFILE itself or inherits the default; a system
# zshrc (macOS) may already have derived it from our ZDOTDIR.
__terax_fix_histfile() {
    'builtin' 'emulate' '-L' 'zsh'
    if [[ -n ${__terax_zdotdir-} && ${HISTFILE-} == $__terax_zdotdir/* ]]; then
        HISTFILE=${ZDOTDIR-$HOME}/${HISTFILE#$__terax_zdotdir/}
    fi
}

__terax_install() {
    'builtin' 'emulate' '-L' 'zsh'
    if (( ${+functions[__terax_bootstrap_cleanup]} )); then
        __terax_bootstrap_cleanup
    fi
    builtin unfunction __terax_fix_histfile __terax_install 2>/dev/null
    if [[ ! -o interactive ]] || (( ${+__terax_installed} )); then
        builtin return 0
    fi
    builtin typeset -g __terax_installed=1
    # A command line is executing (133;C was sent, 133;D is owed).
    builtin typeset -gi __terax_running=0
    # Command to add to the history at the first prompt.
    builtin typeset -g __terax_history=
    # Cache of the last reported directory and its file:// URL.
    builtin typeset -g __terax_cwd= __terax_cwd_url=
    builtin typeset -g __terax_mark_b=$'%{\e]133;B\a%}'

    builtin typeset -ga precmd_functions preexec_functions
    if builtin autoload -Uz +X add-zsh-hook 2>/dev/null; then
        add-zsh-hook precmd __terax_precmd
        add-zsh-hook preexec __terax_preexec
    else
        precmd_functions=(${precmd_functions:#__terax_precmd} __terax_precmd)
        preexec_functions=(${preexec_functions:#__terax_preexec} __terax_preexec)
    fi
}

# Terax passes a command to run at startup (e.g. a task) in
# TERAX_INIT_COMMAND. It is evaluated at top level, after the user's .zshrc.
__terax_init_begin() {
    'builtin' 'emulate' '-L' 'zsh'
    # $1: the status the user's .zshrc ended with.
    builtin typeset -gi __terax_rc_status=$1
    # A Terax privacy tab keeps no history file, even when the user's .zshrc
    # set HISTFILE again (oh-my-zsh does).
    if [[ -n ${TERAX_PRIVATE-} ]]; then
        builtin unset HISTFILE
        builtin typeset -g SAVEHIST=0
    fi
    builtin typeset -g __terax_init=${TERAX_INIT_COMMAND-}
    builtin unset TERAX_INIT_COMMAND
    if [[ -n $__terax_init ]] && (( ${+__terax_installed} )); then
        __terax_history=$__terax_init
        __terax_running=1
        builtin print -n '\e]133;C\a'
    fi
}

__terax_init_end() {
    'builtin' 'emulate' '-L' 'zsh'
    # $1: the status of the initial command. Leave the shell with the status
    # it would have had if the command had been typed (or never existed).
    builtin local -i result=$__terax_rc_status
    if [[ -n $__terax_init ]]; then
        result=$1
        if (( ${+__terax_installed} )); then
            builtin print -n "\e]133;D;$1\a"
            __terax_running=0
        fi
    fi
    builtin unset __terax_init __terax_rc_status
    builtin unfunction __terax_init_begin __terax_init_end
    builtin return $result
}

# From here on ZDOTDIR is the user's again.
if (( ${+functions[__terax_zdotdir_restore]} )); then
    '__terax_zdotdir_restore'
fi
'__terax_fix_histfile'
{
    if [[ -r "${ZDOTDIR-$HOME}/.zshrc" && ! "${ZDOTDIR-$HOME}/.zshrc" -ef "${__terax_zdotdir-}/.zshrc" ]]; then
        'builtin' 'source' '--' "${ZDOTDIR-$HOME}/.zshrc"
    fi
} always {
    '__terax_install'
}
'__terax_init_begin' "$?"; 'builtin' 'eval' "${__terax_init-}"; '__terax_init_end' "$?"
