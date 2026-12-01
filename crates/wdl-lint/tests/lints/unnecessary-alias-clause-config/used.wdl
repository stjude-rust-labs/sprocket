version 1.4

struct Person {
    String name
}

task say_hello {
    command <<<
        "Hello, world!"
    >>>
}