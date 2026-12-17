## This is a test of configuring the `ShellSplitting` severity independently of `ShellCheck`

#@ except: BashSetSyntax, EmptyOutputs, ExpectedRuntimeKeys, HereDocCommands
#@ except: MetaDescription, MissingParameterMeta, ParameterMetaMatched
version 1.4

task unquoted {
    meta {
    }

    parameter_meta {
    }

    input {
        File bam
    }

    command <<<
        samtools index ~{bam}
        echo "$undefined_var"
    >>>

    output {
    }

    requirements {
    }
}
