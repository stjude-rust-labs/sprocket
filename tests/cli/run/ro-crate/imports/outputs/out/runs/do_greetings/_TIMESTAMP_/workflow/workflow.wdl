version 1.4

import "greetings.wdl"
import { say_goodbye } from greetings_mod

workflow do_greetings {
    call greetings.say_hello
    call say_goodbye
}