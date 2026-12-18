version 1.4

task say_hello {
    input {
        String container
    }

    meta {
        container: "My key should be ignored"
    }

    parameter_meta {
        container: {
            description: "Hopefully my key gets updated too...",
            container: "But not me!"
        }
    }

    Object obj = object {
        container: container
    }

    command <<<
        echo "Hello, World! Reporting from `~{task.container}`"
    >>>

    requirements {
        container: container
    }

    hints {
        container: container
    }
}

task say_goodbye {
    input {
        String sep
        Int length
    }

    command <<<
        echo "Goodbye, World! ~{sep='' []}"
    >>>

    # Function names should be left alone
    Int length_result = length([])

    runtime {
        length: length
    }

    hints {
        inputs: input {
            length: hints {
                # hints literal keys should also be ignored
                length: 1
            }
        }
    }
}
