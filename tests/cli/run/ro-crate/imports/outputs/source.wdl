#@ except: UnusedCall

version 1.4

import "greetings.wdl"
import { say_goodbye } from greetings_mod
import "https://raw.githubusercontent.com/stjudecloud/workflows/bda0817465485782077b3242eadcfbe1654379cb/tools/util.wdl"

workflow do_greetings {
    call greetings.say_hello
    call say_goodbye
    call util.split_string {
        string = "hello,world",
        delimiter = ",",
    }
}
