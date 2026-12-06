# Terax shell integration for zsh (login shells); see .zshenv.

if (( ${+functions[__terax_zdotdir_restore]} )); then
    '__terax_zdotdir_restore'
fi
{
    if [[ -r "${ZDOTDIR-$HOME}/.zprofile" && ! "${ZDOTDIR-$HOME}/.zprofile" -ef "${__terax_zdotdir-}/.zprofile" ]]; then
        'builtin' 'source' '--' "${ZDOTDIR-$HOME}/.zprofile"
    fi
} always {
    if (( ${+functions[__terax_zdotdir_hijack]} )); then
        '__terax_zdotdir_hijack'
    fi
}
