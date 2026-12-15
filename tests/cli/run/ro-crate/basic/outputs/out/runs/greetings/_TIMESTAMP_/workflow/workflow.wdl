version 1.4

## Says hello to the world.
task say_hello {
    command <<<
        echo "Hello, world!"
    >>>
}

workflow greetings {
    meta {
        description: "Performs various greetings."
    }

    call say_hello
}