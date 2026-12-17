version 1.1

struct Files {
    File? snv_file_with_a_long_name
    File? indel_file_with_a_long_name
}

workflow repro {
    input {
        Boolean p
        Files files
    }

    String blank = if p then "x" else ""

    String paren = if defined(files.snv_file_with_a_long_name) && defined(files.indel_file_with_a_long_name
    )
        then "x"
        else ""

    output {
        String out = blank + paren
    }
}
