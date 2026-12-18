version 1.2

task a {
    command <<<
        echo "a"
    >>>
}

#@ except: RequirementsSection
task b {
    input {
        String unused
        #@ except: UnusedInput
        Array[String] names
    }

    # 🚀 TODO
    command <<<
        cat <<EOF
        ~{sep=" " names}
        EOF
    >>>
}
