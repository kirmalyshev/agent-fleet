# What CLAUDE_ENV_FILE holds: sourced by each command's shell before the command.
echo 800 >|/proc/$$/oom_score_adj 2>/dev/null
af_mark=/tmp/nolimit-AGENT
read -r af_t _ </proc/uptime
af_then=-999
[ -r $af_mark ] && read -r af_then <$af_mark
if [ $((${af_t%.*} - af_then)) -ge 60 ]; then
    af_s=afc-$$-${af_t%.*}${af_t#*.}.scope
    if XDG_RUNTIME_DIR=/run/user/1000 busctl --user --timeout=1 call org.freedesktop.systemd1 /org/freedesktop/systemd1 \
        org.freedesktop.systemd1.Manager StartTransientUnit 'ssa(sv)a(sa(sv))' "$af_s" fail 5 PIDs au 1 $$ \
        Slice s af-AGENT.slice OOMPolicy s kill CollectMode s inactive-or-failed TasksMax t 40 0 >/dev/null 2>&1
    then
        af_i=0
        while [ $af_i -lt 100 ]; do
            read -r af_cg </proc/$$/cgroup
            case $af_cg in *"$af_s") break ;; esac
            sleep 0.01; af_i=$((af_i+1))
        done
    else
        [ -e $af_mark ] || echo 'agent-fleet: commands run with no memory or process limit' >&2
        echo ${af_t%.*} >|$af_mark
    fi
fi
