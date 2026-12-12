
if [[ ${BASH_VERSINFO[0]} -ge 4 ]]; then
    _sprocket_run_inputs() {
        local candidate
        local -a inputs=()
        compopt +o nospace 2>/dev/null || :
        _sprocket "$@"
        case "$2" in -*|@*|*=*) return 0 ;; esac
        while IFS= read -r candidate; do
            inputs+=("$candidate")
        done < <(command "$1" __complete "$2" "${COMP_LINE:0:COMP_POINT}" 2>/dev/null)
        if ((${#inputs[@]})); then
            COMPREPLY=("${inputs[@]}")
            compopt -o nospace 2>/dev/null || :
        fi
    }
    if [[ ${BASH_VERSINFO[0]} -gt 4 || ${BASH_VERSINFO[1]} -ge 4 ]]; then
        complete -F _sprocket_run_inputs -o nosort -o bashdefault -o default sprocket
    else
        complete -F _sprocket_run_inputs -o bashdefault -o default sprocket
    fi
fi
