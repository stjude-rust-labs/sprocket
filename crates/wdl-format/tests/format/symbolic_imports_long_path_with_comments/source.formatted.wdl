version 1.4

import  # leading comment
    openwdl/very/long/nested/module/path/that/definitely/exceeds/the/max/line/length/csvkit/and/continued/on/one/line  # trailing comment
    as csv
import { Foo } from  # comment before path
    openwdl/very/long/nested/module/path/that/definitely/exceeds/the/max/line/length/csvkit/and/continued/on/one/line  # trailing comment after path

workflow test {
}
