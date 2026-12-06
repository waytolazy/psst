# Psst shell integration for zsh.
#
# Psst starts zsh with ZDOTDIR pointing at this directory, so zsh reads
# these files instead of the user's. Each one hands ZDOTDIR back to the user,
# sources the user's file of the same name, and (while more startup files are
# still to come) points ZDOTDIR here again. The last one, .zshrc, restores
# the user's ZDOTDIR for good and installs the prompt hooks.
#
# Command words are quoted so that aliases cannot change them, and everything
# that needs known options lives in functions that start with `emulate -L zsh`.

# This directory.
'builtin' 'typeset' '-g' __psst_zdotdir="${ZDOTDIR-}"

# The user's ZDOTDIR: its value, and whether it is unset (0), set (1) or
# exported (2). Psst passes the original value in PSST_USER_ZDOTDIR.
'builtin' 'typeset' '-g' __psst_user_zdotdir="${PSST_USER_ZDOTDIR-}"
'builtin' 'typeset' '-g' __psst_user_zdotdir_state=0
if [[ -n "${PSST_USER_ZDOTDIR-}" ]]; then
    __psst_user_zdotdir_state=2
fi
'builtin' 'unset' 'PSST_USER_ZDOTDIR'

# Give ZDOTDIR back to the user.
__psst_zdotdir_restore() {
    'builtin' 'emulate' '-L' 'zsh'
    'builtin' 'unset' 'ZDOTDIR'
    case $__psst_user_zdotdir_state in
        (2) builtin export ZDOTDIR=$__psst_user_zdotdir ;;
        (1) builtin typeset -g ZDOTDIR=$__psst_user_zdotdir ;;
    esac
}

# Remember what the user's startup file left in ZDOTDIR, then point it at
# this directory so zsh finds our next startup file.
__psst_zdotdir_hijack() {
    'builtin' 'emulate' '-L' 'zsh'
    if (( ${+ZDOTDIR} )); then
        __psst_user_zdotdir=$ZDOTDIR
        if [[ ${(t)ZDOTDIR} == *export* ]]; then
            __psst_user_zdotdir_state=2
        else
            __psst_user_zdotdir_state=1
        fi
    else
        __psst_user_zdotdir=
        __psst_user_zdotdir_state=0
    fi
    # Not exported: only this shell needs to see it.
    builtin unset ZDOTDIR
    builtin typeset -g ZDOTDIR=$__psst_zdotdir
}

# Remove everything the startup files defined to find their way around.
__psst_bootstrap_cleanup() {
    'builtin' 'emulate' '-L' 'zsh'
    builtin unset __psst_zdotdir __psst_user_zdotdir __psst_user_zdotdir_state
    builtin unfunction __psst_zdotdir_restore __psst_zdotdir_hijack \
        __psst_zshenv_done __psst_bootstrap_cleanup 2>/dev/null
    builtin return 0
}

__psst_zshenv_done() {
    'builtin' 'emulate' '-L' 'zsh'
    if [[ -o interactive && -o rcs && -n $__psst_zdotdir ]]; then
        __psst_zdotdir_hijack
    else
        # Nothing more of ours will be read: leave ZDOTDIR with the user.
        builtin unset PSST_INIT_COMMAND
        __psst_bootstrap_cleanup
    fi
}

'__psst_zdotdir_restore'
{
    if [[ -r "${ZDOTDIR-$HOME}/.zshenv" && ! "${ZDOTDIR-$HOME}/.zshenv" -ef "${__psst_zdotdir}/.zshenv" ]]; then
        'builtin' 'source' '--' "${ZDOTDIR-$HOME}/.zshenv"
    fi
} always {
    '__psst_zshenv_done'
}
