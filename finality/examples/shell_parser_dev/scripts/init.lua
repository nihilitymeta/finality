-- Trusted fixed fixtures, not player input; this is syntax inspection, never execution.
local parse = horizon.dev_shell_parse
if not parse then
    horizon.log("SHELL_DEV|disabled: build with dev-shell-parser feature")
    return
end
local result = parse("emit 'hello computer' | copy > output")
local rejected = parse("emit |")
assert(result.ok and result.stages == 2 and result.words == 3 and result.redirections == 1)
assert(not rejected.ok)
horizon.log("SHELL_DEV|ok|stages=2|words=3|redirections=1|invalid=rejected")
