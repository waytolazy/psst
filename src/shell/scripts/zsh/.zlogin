# Psst shell integration for zsh; see .zshenv.
#
# Normally never read: .zshrc hands ZDOTDIR back to the user, so zsh finds the
# user's own .zlogin. This file only covers a shell that skipped our .zshrc.

if (( ${+functions[__psst_zdotdir_restore]} )); then
    '__psst_zdotdir_restore'
fi
{
    if [[ -r "${ZDOTDIR-$HOME}/.zlogin" && ! "${ZDOTDIR-$HOME}/.zlogin" -ef "${__psst_zdotdir-}/.zlogin" ]]; then
        'builtin' 'source' '--' "${ZDOTDIR-$HOME}/.zlogin"
    fi
} always {
    if (( ${+functions[__psst_bootstrap_cleanup]} )); then
        '__psst_bootstrap_cleanup'
    fi
}
