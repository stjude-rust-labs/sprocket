version 1.1

task brace_command {
    input {
        String message
    }

    command <<<
		echo ~{message}
        echo spaces
    >>>

    output {
        String result = read_string(stdout())
    }
}

task heredoc_command {
    input {
        String message
    }

    command <<<
		echo ~{message}
        echo spaces
    >>>

    output {
        String result = read_string(stdout())
    }
}
