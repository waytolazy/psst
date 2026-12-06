# Psst shell integration for zsh (login shells); see .zshenv.

if (( ${+functions[__psst_zdotdir_restore]} )); then
    '__psst_zdotdir_restore'
fi
{
    if [[ -r "${ZDOTDIR-$HOME}/.zprofile" && ! "${ZDOTDIR-$HOME}/.zprofile" -ef "${__psst_zdotdir-}/.zprofile" ]]; then
        'builtin' 'source' '--' "${ZDOTDIR-$HOME}/.zprofile"
    fi
} always {
    if (( ${+functions[__psst_zdotdir_hijack]} )); then
        '__psst_zdotdir_hijack'
    fi
}
