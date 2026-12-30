version 1.4

import { say_hello } from "greetings.wdl"
import { say_hello as say_hello_but_aliased } from "greetings.wdl"

workflow run_greetings {
    call say_hello
    call say_hello_but_aliased
}