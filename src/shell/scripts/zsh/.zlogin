# BenchLab shell integration for zsh; see .zshenv.
#
# Normally never read: .zshrc hands ZDOTDIR back to the user, so zsh finds the
# user's own .zlogin. This file only covers a shell that skipped our .zshrc.

if (( ${+functions[__benchlab_zdotdir_restore]} )); then
    '__benchlab_zdotdir_restore'
fi
{
    if [[ -r "${ZDOTDIR-$HOME}/.zlogin" && ! "${ZDOTDIR-$HOME}/.zlogin" -ef "${__benchlab_zdotdir-}/.zlogin" ]]; then
        'builtin' 'source' '--' "${ZDOTDIR-$HOME}/.zlogin"
    fi
} always {
    if (( ${+functions[__benchlab_bootstrap_cleanup]} )); then
        '__benchlab_bootstrap_cleanup'
    fi
}
