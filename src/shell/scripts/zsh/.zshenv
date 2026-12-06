# BenchLab shell integration for zsh.
#
# BenchLab starts zsh with ZDOTDIR pointing at this directory, so zsh reads
# these files instead of the user's. Each one hands ZDOTDIR back to the user,
# sources the user's file of the same name, and (while more startup files are
# still to come) points ZDOTDIR here again. The last one, .zshrc, restores
# the user's ZDOTDIR for good and installs the prompt hooks.
#
# Command words are quoted so that aliases cannot change them, and everything
# that needs known options lives in functions that start with `emulate -L zsh`.

# This directory.
'builtin' 'typeset' '-g' __benchlab_zdotdir="${ZDOTDIR-}"

# The user's ZDOTDIR: its value, and whether it is unset (0), set (1) or
# exported (2). BenchLab passes the original value in BENCHLAB_USER_ZDOTDIR.
'builtin' 'typeset' '-g' __benchlab_user_zdotdir="${BENCHLAB_USER_ZDOTDIR-}"
'builtin' 'typeset' '-g' __benchlab_user_zdotdir_state=0
if [[ -n "${BENCHLAB_USER_ZDOTDIR-}" ]]; then
    __benchlab_user_zdotdir_state=2
fi
'builtin' 'unset' 'BENCHLAB_USER_ZDOTDIR'

# Give ZDOTDIR back to the user.
__benchlab_zdotdir_restore() {
    'builtin' 'emulate' '-L' 'zsh'
    'builtin' 'unset' 'ZDOTDIR'
    case $__benchlab_user_zdotdir_state in
        (2) builtin export ZDOTDIR=$__benchlab_user_zdotdir ;;
        (1) builtin typeset -g ZDOTDIR=$__benchlab_user_zdotdir ;;
    esac
}

# Remember what the user's startup file left in ZDOTDIR, then point it at
# this directory so zsh finds our next startup file.
__benchlab_zdotdir_hijack() {
    'builtin' 'emulate' '-L' 'zsh'
    if (( ${+ZDOTDIR} )); then
        __benchlab_user_zdotdir=$ZDOTDIR
        if [[ ${(t)ZDOTDIR} == *export* ]]; then
            __benchlab_user_zdotdir_state=2
        else
            __benchlab_user_zdotdir_state=1
        fi
    else
        __benchlab_user_zdotdir=
        __benchlab_user_zdotdir_state=0
    fi
    # Not exported: only this shell needs to see it.
    builtin unset ZDOTDIR
    builtin typeset -g ZDOTDIR=$__benchlab_zdotdir
}

# Remove everything the startup files defined to find their way around.
__benchlab_bootstrap_cleanup() {
    'builtin' 'emulate' '-L' 'zsh'
    builtin unset __benchlab_zdotdir __benchlab_user_zdotdir __benchlab_user_zdotdir_state
    builtin unfunction __benchlab_zdotdir_restore __benchlab_zdotdir_hijack \
        __benchlab_zshenv_done __benchlab_bootstrap_cleanup 2>/dev/null
    builtin return 0
}

__benchlab_zshenv_done() {
    'builtin' 'emulate' '-L' 'zsh'
    if [[ -o interactive && -o rcs && -n $__benchlab_zdotdir ]]; then
        __benchlab_zdotdir_hijack
    else
        # Nothing more of ours will be read: leave ZDOTDIR with the user.
        builtin unset BENCHLAB_INIT_COMMAND
        __benchlab_bootstrap_cleanup
    fi
}

'__benchlab_zdotdir_restore'
{
    if [[ -r "${ZDOTDIR-$HOME}/.zshenv" && ! "${ZDOTDIR-$HOME}/.zshenv" -ef "${__benchlab_zdotdir}/.zshenv" ]]; then
        'builtin' 'source' '--' "${ZDOTDIR-$HOME}/.zshenv"
    fi
} always {
    '__benchlab_zshenv_done'
}
