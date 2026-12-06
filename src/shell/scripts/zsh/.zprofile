# BenchLab shell integration for zsh (login shells); see .zshenv.

if (( ${+functions[__benchlab_zdotdir_restore]} )); then
    '__benchlab_zdotdir_restore'
fi
{
    if [[ -r "${ZDOTDIR-$HOME}/.zprofile" && ! "${ZDOTDIR-$HOME}/.zprofile" -ef "${__benchlab_zdotdir-}/.zprofile" ]]; then
        'builtin' 'source' '--' "${ZDOTDIR-$HOME}/.zprofile"
    fi
} always {
    if (( ${+functions[__benchlab_zdotdir_hijack]} )); then
        '__benchlab_zdotdir_hijack'
    fi
}
