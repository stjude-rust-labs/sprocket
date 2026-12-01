version 1.4

import "foo.wdl" alias Foo as Alias
import "bar.wdl"
    alias Bar as BarAlias
    alias Baz as BazAlias
import "used.wdl" alias Person as PersonAlias

#@ except: UnnecessaryAliasClause
import "excepted.wdl" alias Excepted as ExceptedAlias

#@ except: MetaSections
workflow call_used {
    call used.say_hello
}