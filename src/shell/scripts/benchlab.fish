# BenchLab shell integration for fish.
#
# BenchLab starts fish as `fish --init-command 'source <this file>'`, which runs
# after the user's configuration and before the first prompt.
#
# fish 4.0 and newer report the working directory (OSC 7) and mark prompts
# and commands (OSC 133) on their own. For older versions the event handlers
# below do it. Nothing of the user's is wrapped or replaced.

if status is-interactive; and not set -q __benchlab_installed
    set -g __benchlab_installed 1

    if test (string match -r '^\d+' -- "$FISH_VERSION"; or echo 4) -lt 4
        function __benchlab_prompt --on-event fish_prompt
            printf '\e]133;A\a'
        end

        function __benchlab_preexec --on-event fish_preexec
            # Old versions fire this for empty command lines too.
            string match -qr '\S' -- $argv; or return
            set -g __benchlab_running 1
            printf '\e]133;C\a'
        end

        function __benchlab_postexec --on-event fish_postexec
            set -l last_status $status
            set -q __benchlab_running; or return
            set -e __benchlab_running
            printf '\e]133;D;%s\a' $last_status
        end

        function __benchlab_report_cwd --on-variable PWD
            printf '\e]7;file://%s%s\a' "$hostname" (string escape --style=url -- $PWD)
        end
        __benchlab_report_cwd
    end
end

# BenchLab passes a command to run at startup (e.g. a task) in BENCHLAB_INIT_COMMAND.
if set -q BENCHLAB_INIT_COMMAND
    set -l __benchlab_init $BENCHLAB_INIT_COMMAND
    set -e BENCHLAB_INIT_COMMAND
    if test -n "$__benchlab_init"
        printf '\e]133;C\a'
        eval $__benchlab_init
        printf '\e]133;D;%s\a' $status
    end
end
