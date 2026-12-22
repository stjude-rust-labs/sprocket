#!/usr/bin/env bash
export APPTAINERENV_MESSAGE="today's forecast"
apptainer -v exec \
--pwd "/mnt/task/work" \
--containall --cleanenv \
--mount 'type=bind,"src=/test/forecast (1).txt","dst=/mnt/task/inputs/0/forecast (1).txt",ro' \
--mount 'type=bind,"src=/test/attempts/0/command","dst=/mnt/task/command",ro' \
--mount 'type=bind,"src=/test/attempts/0/work","dst=/mnt/task/work"' \
--mount 'type=bind,"src=/test/temp/container_tmp","dst=/tmp"' \
--mount 'type=bind,"src=/test/temp/container_var_tmp","dst=/var/tmp"' \
--mount 'type=bind,"src=/test/attempts/0/stdout","dst=/mnt/task/stdout"' \
--mount 'type=bind,"src=/test/attempts/0/stderr","dst=/mnt/task/stderr"' \
--env \
'LABEL=two words' \
/test/image.sif \
bash -c '"/mnt/task/command" > "/mnt/task/stdout" 2> "/mnt/task/stderr"' \
> /test/attempts/0/apptainer.stdout 2> /test/attempts/0/apptainer.stderr
rc=$?
echo "$rc" > "/test/attempts/0/apptainer_exit_code.tmp" && mv -f "/test/attempts/0/apptainer_exit_code.tmp" "/test/attempts/0/apptainer_exit_code"
exit "$rc"
