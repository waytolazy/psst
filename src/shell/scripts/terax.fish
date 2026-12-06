# Terax shell integration for fish.
#
# Terax starts fish as `fish --init-command 'source <this file>'`, which runs
# after the user's configuration and before the first prompt.
#
# fish 4.0 and newer report the working directory (OSC 7) and mark prompts
# and commands (OSC 133) on their own. For older versions the event handlers
# below do it. Nothing of the user's is wrapped or replaced.

if status is-interactive; and not set -q __terax_installed
    set -g __terax_installed 1

    if test (string match -r '^\d+' -- "$FISH_VERSION"; or echo 4) -lt 4
        function __terax_prompt --on-event fish_prompt
            printf '\e]133;A\a'
        end

        function __terax_preexec --on-event fish_preexec
            # Old versions fire this for empty command lines too.
            string match -qr '\S' -- $argv; or return
            set -g __terax_running 1
            printf '\e]133;C\a'
        end

        function __terax_postexec --on-event fish_postexec
            set -l last_status $status
            set -q __terax_running; or return
            set -e __terax_running
            printf '\e]133;D;%s\a' $last_status
        end

        function __terax_report_cwd --on-variable PWD
            printf '\e]7;file://%s%s\a' "$hostname" (string escape --style=url -- $PWD)
        end
        __terax_report_cwd
    end
end

# Terax passes a command to run at startup (e.g. a task) in TERAX_INIT_COMMAND.
if set -q TERAX_INIT_COMMAND
    set -l __terax_init $TERAX_INIT_COMMAND
    set -e TERAX_INIT_COMMAND
    if test -n "$__terax_init"
        printf '\e]133;C\a'
        eval $__terax_init
        printf '\e]133;D;%s\a' $status
    end
end
