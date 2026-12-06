# BenchLab shell integration for zsh (interactive shells); see .zshenv.
#
# Loads the user's .zshrc with their ZDOTDIR restored, then installs precmd
# and preexec hooks that report the working directory (OSC 7) and mark
# prompts and commands (OSC 133 A/B/C/D). The functions are defined before
# the user's file is read so that the user's aliases cannot alter them.

# Percent-encode $1 into REPLY, byte by byte.
__benchlab_urlencode() {
    'builtin' 'emulate' '-L' 'zsh' '-o' 'extended_glob' '-o' 'no_multibyte'
    REPLY=${1//(#m)[^a-zA-Z0-9\/._~-]/%${(l:2::0:)$(( [##16] #MATCH ))}}
}

__benchlab_precmd() {
    'builtin' 'local' '-i' __benchlab_status=$?
    # `%{...%}` in PS1 only works with prompt_percent; check the user's setting
    # before `emulate` resets it locally.
    'builtin' 'local' '-i' __benchlab_percent=0
    if [[ -o prompt_percent ]]; then
        __benchlab_percent=1
    fi
    'builtin' 'emulate' '-L' 'zsh'

    # Some plugins call the precmd hooks from a widget to refresh the prompt;
    # nothing has finished and no new prompt starts then.
    if builtin zle; then
        builtin return 0
    fi

    if (( __benchlab_running )); then
        builtin print -n "\e]133;D;${__benchlab_status}\a"
    fi
    __benchlab_running=0

    if [[ -n $__benchlab_history ]]; then
        builtin print -sr -- $__benchlab_history
        __benchlab_history=
    fi

    if [[ $PWD != $__benchlab_cwd || -z $__benchlab_cwd_url ]]; then
        __benchlab_cwd=$PWD
        builtin local REPLY
        __benchlab_urlencode $PWD
        __benchlab_cwd_url=file://${HOST-}$REPLY
    fi
    builtin print -rn -- $'\e]7;'$__benchlab_cwd_url$'\a\e]133;A\a'

    # Mark the end of the prompt. This must happen after prompt themes have
    # set PS1, so stay the last precmd hook.
    if (( __benchlab_percent )); then
        PS1=${PS1//$__benchlab_mark_b}$__benchlab_mark_b
    fi
    if [[ ${precmd_functions[-1]-} != __benchlab_precmd ]]; then
        precmd_functions=(${precmd_functions:#__benchlab_precmd} __benchlab_precmd)
    fi
}

__benchlab_preexec() {
    'builtin' 'emulate' '-L' 'zsh'
    # Don't leave the mark in PS1 for themes that derive a new prompt from it.
    PS1=${PS1//$__benchlab_mark_b}
    builtin print -n '\e]133;C\a'
    __benchlab_running=1
}

# The user's .zshrc sets HISTFILE itself or inherits the default; a system
# zshrc (macOS) may already have derived it from our ZDOTDIR.
__benchlab_fix_histfile() {
    'builtin' 'emulate' '-L' 'zsh'
    if [[ -n ${__benchlab_zdotdir-} && ${HISTFILE-} == $__benchlab_zdotdir/* ]]; then
        HISTFILE=${ZDOTDIR-$HOME}/${HISTFILE#$__benchlab_zdotdir/}
    fi
}

__benchlab_install() {
    'builtin' 'emulate' '-L' 'zsh'
    if (( ${+functions[__benchlab_bootstrap_cleanup]} )); then
        __benchlab_bootstrap_cleanup
    fi
    builtin unfunction __benchlab_fix_histfile __benchlab_install 2>/dev/null
    if [[ ! -o interactive ]] || (( ${+__benchlab_installed} )); then
        builtin return 0
    fi
    builtin typeset -g __benchlab_installed=1
    # A command line is executing (133;C was sent, 133;D is owed).
    builtin typeset -gi __benchlab_running=0
    # Command to add to the history at the first prompt.
    builtin typeset -g __benchlab_history=
    # Cache of the last reported directory and its file:// URL.
    builtin typeset -g __benchlab_cwd= __benchlab_cwd_url=
    builtin typeset -g __benchlab_mark_b=$'%{\e]133;B\a%}'

    builtin typeset -ga precmd_functions preexec_functions
    if builtin autoload -Uz +X add-zsh-hook 2>/dev/null; then
        add-zsh-hook precmd __benchlab_precmd
        add-zsh-hook preexec __benchlab_preexec
    else
        precmd_functions=(${precmd_functions:#__benchlab_precmd} __benchlab_precmd)
        preexec_functions=(${preexec_functions:#__benchlab_preexec} __benchlab_preexec)
    fi
}

# BenchLab passes a command to run at startup (e.g. a task) in
# BENCHLAB_INIT_COMMAND. It is evaluated at top level, after the user's .zshrc.
__benchlab_init_begin() {
    'builtin' 'emulate' '-L' 'zsh'
    # $1: the status the user's .zshrc ended with.
    builtin typeset -gi __benchlab_rc_status=$1
    # A BenchLab privacy tab keeps no history file, even when the user's .zshrc
    # set HISTFILE again (oh-my-zsh does).
    if [[ -n ${BENCHLAB_PRIVATE-} ]]; then
        builtin unset HISTFILE
        builtin typeset -g SAVEHIST=0
    fi
    builtin typeset -g __benchlab_init=${BENCHLAB_INIT_COMMAND-}
    builtin unset BENCHLAB_INIT_COMMAND
    if [[ -n $__benchlab_init ]] && (( ${+__benchlab_installed} )); then
        __benchlab_history=$__benchlab_init
        __benchlab_running=1
        builtin print -n '\e]133;C\a'
    fi
}

__benchlab_init_end() {
    'builtin' 'emulate' '-L' 'zsh'
    # $1: the status of the initial command. Leave the shell with the status
    # it would have had if the command had been typed (or never existed).
    builtin local -i result=$__benchlab_rc_status
    if [[ -n $__benchlab_init ]]; then
        result=$1
        if (( ${+__benchlab_installed} )); then
            builtin print -n "\e]133;D;$1\a"
            __benchlab_running=0
        fi
    fi
    builtin unset __benchlab_init __benchlab_rc_status
    builtin unfunction __benchlab_init_begin __benchlab_init_end
    builtin return $result
}

# From here on ZDOTDIR is the user's again.
if (( ${+functions[__benchlab_zdotdir_restore]} )); then
    '__benchlab_zdotdir_restore'
fi
'__benchlab_fix_histfile'
{
    if [[ -r "${ZDOTDIR-$HOME}/.zshrc" && ! "${ZDOTDIR-$HOME}/.zshrc" -ef "${__benchlab_zdotdir-}/.zshrc" ]]; then
        'builtin' 'source' '--' "${ZDOTDIR-$HOME}/.zshrc"
    fi
} always {
    '__benchlab_install'
}
'__benchlab_init_begin' "$?"; 'builtin' 'eval' "${__benchlab_init-}"; '__benchlab_init_end' "$?"
