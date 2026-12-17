version 1.4

task valid_preemptible {
    command <<<
        echo "~{task.preemptible}"
    >>>

    output {
        Int p = task.preemptible
    }

    hints {
        preemptible: 2
    }
}

task invalid_types_and_scopes {
    command <<<>>>

    output {
        Int? prev_p = task.previous.preemptible
    }

    requirements {
        max_retries: task.preemptible
    }

    hints {
        preemptible: true
    }
}
