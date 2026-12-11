version 1.4

task probe {
    input {
        File data
        Int failures = 0
        Int delay = 0
    }

    command <<<
        set -euo pipefail
        sleep ~{delay}
        if [ ~{task.attempt} -lt ~{failures} ]; then
            exit 17
        fi
        cat "~{data}"
        echo "probe stderr" >&2
    >>>

    requirements {
        container: "ubuntu@sha256:fd7fe639db24c4e005643921beea92bc449aac4f4d40d60cd9ad9ab6456aec01"
        cpu: 1
        memory: "256 MiB"
        max_retries: 1
    }

    output {
        String message = read_string(stdout())
        String diagnostic = read_string(stderr())
        Int attempt = task.attempt
    }
}

workflow failure {
    input {
        File data
    }

    call probe as upstream {
        data,
        failures = 2,
    }
    call probe as downstream after upstream {
        data,
    }

    output {
        String unexpected = downstream.message
    }
}
