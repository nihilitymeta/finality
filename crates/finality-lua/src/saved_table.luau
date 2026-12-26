-- Whether a mob's data is still what was last saved. Strings compare by address and nothing leaves the VM, so this
-- costs a fraction of converting the table.
local function copy(t)
    local c = table.clone(t)
    for k, v in c do
        if type(v) == "table" then c[k] = copy(v) end
    end
    return c
end

-- `b` is a copy: a tree without metatables, so this ends whatever scripts put into `a`.
local function same(a, b)
    if getmetatable(a) ~= nil then return false end
    for k, v in a do
        local old = b[k]
        if v ~= old and not (type(v) == "table" and type(old) == "table" and same(v, old)) then return false end
    end
    for k in b do
        if a[k] == nil then return false end
    end
    return true
end

return copy, same
