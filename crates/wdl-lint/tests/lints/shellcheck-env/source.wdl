## This is a test of `env` declarations not triggering SC2154

#@ except: BashSetSyntax, EmptyOutputs, UnknownRuntimeKeys, DeprecatedRuntimeKey, RecommendedRuntimeKeys, HereDocCommands
#@ except: MetaDescription, MissingParameterMeta, ExtraneousParameterMeta, ParameterMetaOrder

version 1.2

task test_env {
    meta {}

    parameter_meta {}

    input {
        env String unbound_env
        env String bound_env = "a"
        String not_env
    }

    env String private_env = "b"

    command <<<
        set -eo pipefail

        echo "$unbound_env" "$bound_env" "$private_env"
        echo "$not_env"
    >>>

    output {}

    runtime {}
}

task test_private_only {
    meta {}

    parameter_meta {}

    env String only_private = "c"

    command <<<
        set -eo pipefail

        echo "$only_private"
    >>>

    output {}

    runtime {}
}

task test_other_task {
    meta {}

    parameter_meta {}

    command <<<
        set -eo pipefail

        echo "$unbound_env"
    >>>

    output {}

    runtime {}
}
