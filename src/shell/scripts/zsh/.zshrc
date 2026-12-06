# Psst shell integration for zsh (interactive shells); see .zshenv.
#
# Loads the user's .zshrc with their ZDOTDIR restored, then installs precmd
# and preexec hooks that report the working directory (OSC 7) and mark
# prompts and commands (OSC 133 A/B/C/D). The functions are defined before
# the user's file is read so that the user's aliases cannot alter them.

# Percent-encode $1 into REPLY, byte by byte.
__psst_urlencode() {
    'builtin' 'emulate' '-L' 'zsh' '-o' 'extended_glob' '-o' 'no_multibyte'
    REPLY=${1//(#m)[^a-zA-Z0-9\/._~-]/%${(l:2::0:)$(( [##16] #MATCH ))}}
}

__psst_precmd() {
    'builtin' 'local' '-i' __psst_status=$?
    # `%{...%}` in PS1 only works with prompt_percent; check the user's setting
    # before `emulate` resets it locally.
    'builtin' 'local' '-i' __psst_percent=0
    if [[ -o prompt_percent ]]; then
        __psst_percent=1
    fi
    'builtin' 'emulate' '-L' 'zsh'

    # Some plugins call the precmd hooks from a widget to refresh the prompt;
    # nothing has finished and no new prompt starts then.
    if builtin zle; then
        builtin return 0
    fi

    if (( __psst_running )); then
        builtin print -n "\e]133;D;${__psst_status}\a"
    fi
    __psst_running=0

    if [[ -n $__psst_history ]]; then
        builtin print -sr -- $__psst_history
        __psst_history=
    fi

    if [[ $PWD != $__psst_cwd || -z $__psst_cwd_url ]]; then
        __psst_cwd=$PWD
        builtin local REPLY
        __psst_urlencode $PWD
        __psst_cwd_url=file://${HOST-}$REPLY
    fi
    builtin print -rn -- $'\e]7;'$__psst_cwd_url$'\a\e]133;A\a'

    # Mark the end of the prompt. This must happen after prompt themes have
    # set PS1, so stay the last precmd hook.
    if (( __psst_percent )); then
        PS1=${PS1//$__psst_mark_b}$__psst_mark_b
    fi
    if [[ ${precmd_functions[-1]-} != __psst_precmd ]]; then
        precmd_functions=(${precmd_functions:#__psst_precmd} __psst_precmd)
    fi
}

__psst_preexec() {
    'builtin' 'emulate' '-L' 'zsh'
    # Don't leave the mark in PS1 for themes that derive a new prompt from it.
    PS1=${PS1//$__psst_mark_b}
    builtin print -n '\e]133;C\a'
    __psst_running=1
}

# The user's .zshrc sets HISTFILE itself or inherits the default; a system
# zshrc (macOS) may already have derived it from our ZDOTDIR.
__psst_fix_histfile() {
    'builtin' 'emulate' '-L' 'zsh'
    if [[ -n ${__psst_zdotdir-} && ${HISTFILE-} == $__psst_zdotdir/* ]]; then
        HISTFILE=${ZDOTDIR-$HOME}/${HISTFILE#$__psst_zdotdir/}
    fi
}

__psst_install() {
    'builtin' 'emulate' '-L' 'zsh'
    if (( ${+functions[__psst_bootstrap_cleanup]} )); then
        __psst_bootstrap_cleanup
    fi
    builtin unfunction __psst_fix_histfile __psst_install 2>/dev/null
    if [[ ! -o interactive ]] || (( ${+__psst_installed} )); then
        builtin return 0
    fi
    builtin typeset -g __psst_installed=1
    # A command line is executing (133;C was sent, 133;D is owed).
    builtin typeset -gi __psst_running=0
    # Command to add to the history at the first prompt.
    builtin typeset -g __psst_history=
    # Cache of the last reported directory and its file:// URL.
    builtin typeset -g __psst_cwd= __psst_cwd_url=
    builtin typeset -g __psst_mark_b=$'%{\e]133;B\a%}'

    builtin typeset -ga precmd_functions preexec_functions
    if builtin autoload -Uz +X add-zsh-hook 2>/dev/null; then
        add-zsh-hook precmd __psst_precmd
        add-zsh-hook preexec __psst_preexec
    else
        precmd_functions=(${precmd_functions:#__psst_precmd} __psst_precmd)
        preexec_functions=(${preexec_functions:#__psst_preexec} __psst_preexec)
    fi
}

# Psst passes a command to run at startup (e.g. a task) in
# PSST_INIT_COMMAND. It is evaluated at top level, after the user's .zshrc.
__psst_init_begin() {
    'builtin' 'emulate' '-L' 'zsh'
    # $1: the status the user's .zshrc ended with.
    builtin typeset -gi __psst_rc_status=$1
    # A Psst privacy tab keeps no history file, even when the user's .zshrc
    # set HISTFILE again (oh-my-zsh does).
    if [[ -n ${PSST_PRIVATE-} ]]; then
        builtin unset HISTFILE
        builtin typeset -g SAVEHIST=0
    fi
    builtin typeset -g __psst_init=${PSST_INIT_COMMAND-}
    builtin unset PSST_INIT_COMMAND
    if [[ -n $__psst_init ]] && (( ${+__psst_installed} )); then
        __psst_history=$__psst_init
        __psst_running=1
        builtin print -n '\e]133;C\a'
    fi
}

__psst_init_end() {
    'builtin' 'emulate' '-L' 'zsh'
    # $1: the status of the initial command. Leave the shell with the status
    # it would have had if the command had been typed (or never existed).
    builtin local -i result=$__psst_rc_status
    if [[ -n $__psst_init ]]; then
        result=$1
        if (( ${+__psst_installed} )); then
            builtin print -n "\e]133;D;$1\a"
            __psst_running=0
        fi
    fi
    builtin unset __psst_init __psst_rc_status
    builtin unfunction __psst_init_begin __psst_init_end
    builtin return $result
}

# From here on ZDOTDIR is the user's again.
if (( ${+functions[__psst_zdotdir_restore]} )); then
    '__psst_zdotdir_restore'
fi
'__psst_fix_histfile'
{
    if [[ -r "${ZDOTDIR-$HOME}/.zshrc" && ! "${ZDOTDIR-$HOME}/.zshrc" -ef "${__psst_zdotdir-}/.zshrc" ]]; then
        'builtin' 'source' '--' "${ZDOTDIR-$HOME}/.zshrc"
    fi
} always {
    '__psst_install'
}
'__psst_init_begin' "$?"; 'builtin' 'eval' "${__psst_init-}"; '__psst_init_end' "$?"
