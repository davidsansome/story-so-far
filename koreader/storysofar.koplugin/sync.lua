--[[
    HTTP Sync client for talking to the StorySoFar FastAPI server.
]]

local http = require("socket.http")
local ltn12 = require("ltn12")
local json = require("json")
local logger = require("logger")
local util = require("util")

local Sync = {}

local function normalize_base_url(url)
    if not url then return "" end
    return (url:gsub("/+$", ""))
end

local function build_headers(api_token, extra)
    local headers = {}
    if api_token and api_token ~= "" then
        headers["Authorization"] = "Bearer " .. api_token
    end
    if extra then
        for k, v in pairs(extra) do
            headers[k] = v
        end
    end
    return headers
end

local function request_json(method, url, api_token, body_tbl, timeout)
    http.TIMEOUT = timeout or 15
    local resp_chunks = {}
    local payload = body_tbl and json.encode(body_tbl) or nil
    local headers = build_headers(api_token, {
        ["Accept"] = "application/json",
    })
    local source = nil
    if payload then
        headers["Content-Type"] = "application/json"
        headers["Content-Length"] = tostring(#payload)
        source = ltn12.source.string(payload)
    end

    local ok, code, resp_headers = http.request({
        url = url,
        method = method,
        headers = headers,
        source = source,
        sink = ltn12.sink.table(resp_chunks),
    })

    if not ok then
        return nil, "Network error: " .. tostring(code)
    end
    local raw = table.concat(resp_chunks)
    if tonumber(code) and tonumber(code) >= 400 then
        local decoded = pcall(json.decode, raw) and json.decode(raw) or nil
        local detail = decoded and decoded.detail or raw
        return nil, string.format("HTTP %s: %s", tostring(code), tostring(detail))
    end
    local ok_dec, data = pcall(json.decode, raw)
    if not ok_dec then
        return nil, "Invalid JSON from server"
    end
    return data, nil, resp_headers
end

function Sync.ping(base_url, api_token)
    local url = normalize_base_url(base_url) .. "/api/sync/ping"
    return request_json("GET", url, api_token, nil, 6)
end

function Sync.matchBook(base_url, api_token, book_info)
    local url = normalize_base_url(base_url) .. "/api/sync/match"
    return request_json("POST", url, api_token, book_info, 10)
end

function Sync.listBooks(base_url, api_token)
    local url = normalize_base_url(base_url) .. "/api/sync/books"
    return request_json("GET", url, api_token, nil, 10)
end

function Sync.getStatus(base_url, api_token, book_id)
    local url = normalize_base_url(base_url) .. "/api/sync/books/" .. book_id .. "/status"
    return request_json("GET", url, api_token, nil, 8)
end

--- Download .storysofar.sqlite atomically into dest_path.
--- Returns: (status: "updated"|"not_modified"|nil, new_etag_or_err)
function Sync.downloadSidecar(base_url, api_token, book_id, dest_path, current_etag)
    http.TIMEOUT = 45
    local url = normalize_base_url(base_url) .. "/api/sync/books/" .. book_id .. "/sidecar?format=sqlite"
    local headers = build_headers(api_token, {})
    if current_etag and current_etag ~= "" then
        headers["If-None-Match"] = current_etag
    end

    local parent_dir = dest_path:match("^(.*)[/\\][^/\\]+$")
    if parent_dir and parent_dir ~= "" then
        util.makePath(parent_dir)
    end

    local tmp_path = dest_path .. ".tmp"
    local f, ferr = io.open(tmp_path, "wb")
    if not f then
        return nil, "Cannot write cache file: " .. tostring(ferr)
    end

    local ok, code, resp_headers = http.request({
        url = url,
        method = "GET",
        headers = headers,
        sink = ltn12.sink.file(f),
    })

    if not ok then
        os.remove(tmp_path)
        return nil, "Download failed: " .. tostring(code)
    end

    local status_num = tonumber(code) or 0
    if status_num == 304 then
        os.remove(tmp_path)
        return "not_modified", current_etag
    end

    if status_num < 200 or status_num >= 300 then
        os.remove(tmp_path)
        return nil, "Server returned HTTP " .. tostring(code)
    end

    os.remove(dest_path)
    local renamed, rerr = os.rename(tmp_path, dest_path)
    if not renamed then
        os.remove(tmp_path)
        return nil, "Failed to save sidecar: " .. tostring(rerr)
    end

    local new_etag = resp_headers and (resp_headers["etag"] or resp_headers["ETag"]) or nil
    logger.info("StorySoFar: downloaded sidecar to", dest_path, "etag=", new_etag)
    return "updated", new_etag
end

return Sync
