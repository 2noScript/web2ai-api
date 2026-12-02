# Checklist triển khai OpenAI tool calling

Trạng thái: hoàn tất các mục checklist trong phạm vi function tool calling. HTTP app 16/16 đạt, Rust 53 đạt, số retry và độ trễ đã đo. Auth regression được kiểm chứng riêng khi bật yêu cầu API key. Xem [báo cáo](TOOL_CALLING_TEST_REPORT.md) và [số liệu HTTP](TOOL_CALLING_HTTP_RESULTS.json).

## Cách cập nhật

- Chỉ đổi `[ ]` thành `[x]` khi hoàn thành mục đó và có kiểm chứng phù hợp.
- Mục triển khai và mục test được đánh dấu riêng; viết code xong không đồng nghĩa test đã đạt.
- Khi test bị chặn, giữ `[ ]` và ghi nguyên nhân trong nhật ký cuối tài liệu.
- Ghi lệnh, kết quả và bằng chứng ngắn gọn sau mỗi giai đoạn; không ghi API key, token hoặc nội dung riêng tư.
- Nếu sửa code làm mất hiệu lực kiểm chứng cũ, mở lại các mục test liên quan.

## 0. Phạm vi và khảo sát

- [x] Kiểm tra request/response hiện tại trong `desktop/src-tauri/src/openai.rs`.
- [x] Kiểm tra luồng chat, SSE và chuyển prompt tới DeepSeek.
- [x] Kiểm tra lưu lịch sử, chống trùng và giới hạn lịch sử hiện tại.
- [x] Kiểm tra bộ test Rust và tích hợp SDK Node.js/Python hiện có.
- [x] Đối chiếu tài liệu function calling chính thức của OpenAI.
- [x] Chốt phạm vi giai đoạn này: `/v1/chat/completions`, function tools, JSON và SSE; agent thực thi tool local.
- [x] Tách `/v1/responses`, tool free-form `type: "custom"` và built-in tools khỏi phạm vi giai đoạn này; chưa tuyên bố tương thích mọi agent.
- [x] Chạy bộ test hiện tại để ghi nhận baseline trước khi sửa code.
- [x] Chốt bảng tính năng hỗ trợ, giá trị mặc định và lỗi cho tính năng ngoài phạm vi.

## 1. Hợp đồng API và fixture

- [x] Tạo fixture request khai báo `tools` với tên, mô tả, `parameters`, `strict`.
- [x] Tạo fixture cho `tool_choice`: mặc định, `none`, `auto`, `required`, chỉ định function.
- [x] Tạo fixture `parallel_tool_calls` mặc định, `true` và `false`.
- [x] Tạo fixture assistant message có `content: null`, `tool_calls` và arguments dạng chuỗi JSON.
- [x] Tạo fixture kết quả tool với `role: "tool"`, `tool_call_id`, `content`.
- [x] Tạo fixture response thường, response gọi tool, SSE và lỗi.
- [x] Chốt xử lý `tools` kết hợp `response_format`, schema không hỗ trợ và tham số ngoài phạm vi; không âm thầm bỏ qua.

## 2. Kiểu dữ liệu và validation

File chính: `desktop/src-tauri/src/openai.rs`, `desktop/src-tauri/src/server/mod.rs`.

- [x] Thêm kiểu function definition, tool choice và tool call.
- [x] Bổ sung request fields `tools`, `tool_choice`, `parallel_tool_calls`.
- [x] Bổ sung message fields `tool_calls`, `tool_call_id` và tên khi áp dụng.
- [x] Cho phép response `content` null và trả `finish_reason: "tool_calls"`.
- [x] Kiểm tra tên function, khai báo trùng tên, schema và function được chỉ định.
- [x] Kiểm tra các ràng buộc schema của `strict: true` trong phạm vi hỗ trợ.
- [x] Kiểm tra message tool và liên kết ID trong hội thoại gửi lên.
- [x] Chuẩn hóa lỗi HTTP thành envelope OpenAI với `message`, `type`, `param`, `code`.
- [x] Unit test round-trip dữ liệu giữ nguyên tất cả tool fields.
- [x] Unit test request hợp lệ, request sai và khả năng tương thích chat cũ.

- [x] Kiểm chứng tool do client cung cấp với tên và schema tùy ý; không phụ thuộc tool mẫu hoặc danh sách tool provider.

## 3. Adapter cho upstream web

Module dự kiến: `desktop/src-tauri/src/tool_calling.rs`.

- [x] Tạo biểu diễn nội bộ phân biệt câu trả lời cuối với yêu cầu gọi tool.
- [x] Chuyển tool definitions và hội thoại sang prompt upstream, phân biệt rõ hướng dẫn và dữ liệu tool.
- [x] Parse kết quả upstream thành tool calls hoặc câu trả lời cuối.
- [x] Kiểm tra tên tool trong danh sách được cung cấp và arguments là JSON object hợp lệ.
- [x] Thực thi quy tắc `none`, `auto`, `required` và chỉ định function.
- [x] Thực thi giới hạn tối đa một call khi `parallel_tool_calls: false`.
- [x] Kiểm tra arguments theo schema khi `strict: true`.
- [x] Sinh call ID duy nhất, giữ ổn định trong response và lịch sử.
- [x] Giới hạn một lượt yêu cầu sửa output; vẫn sai thì trả lỗi rõ ràng.
- [x] Không suy diễn thêm hành động hoặc phát call sai để cứu output hỏng.
- [x] Không thực thi tool local trong gateway.
- [x] Unit test output đúng, JSON hỏng, tool không tồn tại, sai schema và vi phạm tool choice.
- [x] Unit test code block/JSON trong câu trả lời thông thường không bị nhận nhầm thành tool call.

## 4. Lịch sử, session, cache và failover

File chính: `desktop/src-tauri/src/session/mod.rs`, `desktop/src-tauri/src/chat_service.rs`.

- [x] Lưu message đầy đủ thay vì chỉ cặp role/text; đọc được lịch sử cũ.
- [x] Thay cơ chế chống trùng bằng prefix 80 ký tự bằng cách đồng bộ có xét thứ tự và call ID.
- [x] Giữ những lượt có nội dung giống nhau nhưng là hành động riêng biệt.
- [x] Cắt lịch sử theo nhóm hoàn chỉnh, tránh để lại tool call hoặc kết quả mồ côi.
- [x] Hỗ trợ đầy đủ lịch sử client gửi lên mà không cần `X-Session-Id`.
- [x] Hỗ trợ session liên tục mà không nhân đôi message khi gửi lại lịch sử.
- [x] Khôi phục ngữ cảnh tool khi failover sang profile khác.
- [x] Không lưu prompt chuyển đổi và lượt sửa output vào lịch sử công khai.
- [x] Rà soát cache: khóa phải xét tools và cấu hình liên quan, hoặc bỏ qua cache cho lượt tool.
- [x] Test nhiều tool có kết quả trả khác thứ tự và liên kết theo ID.
- [x] Test hai session đồng thời, hội thoại dài, restart và failover bằng mock.

## 5. JSON response và SSE

- [x] Dùng chung kết quả đã validate cho JSON và SSE.
- [x] Với lượt tool, buffer output upstream để validate trước khi phát tool chunks; ghi rõ giới hạn độ trễ.
- [x] Trả `delta.tool_calls` với `index`, call ID, type và function fields đúng cấu trúc.
- [x] Ghép các mảnh arguments thành đúng chuỗi JSON ban đầu, kể cả Unicode và ký tự escape.
- [x] Kết thúc lượt tool bằng `finish_reason: "tool_calls"` và `[DONE]`.
- [x] Giữ `finish_reason: "stop"` cho câu trả lời hoàn tất thông thường; xử lý cắt ngắn theo khả năng upstream quan sát được.
- [x] ID response và model nhất quán trong toàn bộ stream.
- [x] Xử lý lỗi trước/sau khi gửi header, timeout và client hủy kết nối.
- [x] Không retry/failover phát lại kết quả sau khi đã phát dữ liệu nội dung hoặc tool cho client.
- [x] Test HTTP JSON và SSE với mock provider, gồm nhiều calls và output upstream hỏng.

## 6. SDK chính thức và vòng lặp agent local

File chính: `tests/node/openai_sdk.test.ts`, `tests/python/test_openai_sdk.py`, `tests/run_all.sh`.

- [x] Cho phép chạy contract/SDK tests bằng mock provider và dữ liệu tạm, không cần credentials thật.
- [x] Node SDK: đọc tool calls, thực thi function mẫu, gửi kết quả và nhận trả lời cuối.
- [x] Python SDK: kiểm chứng cùng vòng lặp với API SDK chuẩn.
- [x] Cả hai SDK: đọc stream và ghép tool calls chính xác.
- [x] Cả hai SDK: kiểm chứng tool choice, nhiều calls, strict schema và lỗi HTTP.
- [x] Test tool trả lỗi: agent chuyển lỗi thành tool result, model tiếp tục xử lý.
- [x] Tạo agent test với `read_file`, `write_file`, `run_command` trong thư mục tạm.
- [x] Giới hạn đường dẫn, lệnh, thời gian chạy và số vòng lặp của agent test.
- [x] Chạy kịch bản đọc file → sửa file → chạy kiểm tra → đọc kết quả → trả lời hoàn tất.
- [x] Kiểm tra nội dung file và kết quả lệnh thật, không chỉ dựa vào lời model báo thành công.
- [x] Chạy kịch bản agent với JSON và streaming; dọn dữ liệu tạm sau test.

## 7. Upstream thật và regression

- [x] Chốt tập tình huống và số lần lặp trước khi chạy live, ghi riêng cho từng model.
- [x] Chạy live với `deepseek:deepseek-chat`.
- [x] Chạy live với `deepseek:deepseek-reasoner`.
- [x] Kiểm tra tool choice, nhiều tool, strict schema và vòng lặp nhiều lượt trên upstream thật.
- [x] Ghi tỷ lệ chọn đúng tool, arguments hợp lệ, số retry và số tác vụ hoàn tất.
- [x] Ghi độ trễ toàn lượt và thời gian tới chunk tool đầu tiên.
- [x] Báo riêng lỗi model, lỗi adapter, lỗi upstream/auth/rate limit và lỗi tool local.
- [x] Chạy lại Rust tests và bộ SDK regression hiện có: chat, JSON output, vision, auth và session.
- [x] Chạy kiểm tra frontend/build phù hợp nếu thay đổi kiểu dữ liệu dùng chung hoặc ảnh hưởng desktop.

## 8. Tài liệu và nghiệm thu

- [x] Cập nhật `/openapi.json` và `/docs` theo hành vi đã kiểm chứng.
- [x] Cập nhật README với ví dụ tool calling Node.js và Python.
- [x] Ghi rõ tính năng hỗ trợ, tính năng chưa hỗ trợ, streaming có buffer và giới hạn strict schema.
- [x] Ghi lệnh chạy mock tests, SDK tests, agent local tests và live tests.
- [x] Toàn bộ contract tests và SDK tests trong phạm vi đã chốt đạt.
- [x] Agent local hoàn tất tác vụ với bằng chứng file/lệnh thực tế.
- [x] Regression đạt hoặc mọi blocker được ghi rõ; không đánh dấu đạt cho test chưa chạy.
- [x] Báo cáo live được ghi riêng; không đồng nhất đúng giao thức với model chọn đúng hành động.
- [x] Review diff để bảo đảm thay đổi chỉ thuộc phạm vi tool calling và các phụ thuộc cần thiết.

## Nhật ký thực hiện và kiểm chứng

Kết quả mới nhất ngày 2026-12-03; các lần bị chặn trước đây không được tính là test đạt.

| Giai đoạn | Trạng thái | Bằng chứng / giới hạn |
|---|---|---|
| Baseline trước thay đổi | Đã ghi nhận | 26 đạt, 1 ignored; trước đây TCP bị chặn |
| Rust hiện tại | Đạt | `cargo test --manifest-path desktop/src-tauri/Cargo.toml --lib`: 53 đạt, 1 ignored; TCP đạt |
| Contract SDK / agent local | Đạt | `./tests/run_tool_contract.sh`: Node 8/8, Python 20/20; thao tác file/lệnh thật |
| HTTP qua app | Đạt | Hai model × JSON/SSE × bốn kịch bản: 16/16; 28/28 calls chọn đúng và arguments hợp lệ |
| Retry nội bộ adapter | Đã đo | Header `x-web2ai-tool-retries`: 0 lần sửa output trên 40 HTTP requests; không bao gồm SDK retry hay profile failover |
| Độ trễ | Đã đo | Toàn tác vụ và tới chunk tool đầu, chi tiết theo model trong `TOOL_CALLING_HTTP_RESULTS.json` |
| SDK regression nghiệp vụ | Đạt | App dev: Node 8 và Python 8 ca chat/JSON/SSE/vision/session đạt |
| SDK auth regression | Đạt riêng | Debug app bỏ auth mặc định; Node/Python mỗi SDK 1 ca 401 đạt trên gateway cùng code, `REQUIRE_API_KEY=true`, DB snapshot |
| Desktop build | Đạt | TypeScript/Vite build đã kiểm chứng; thay đổi cuối chỉ ở backend và harness |
| Retry header regression | Đạt | Test sửa output thành công, output vẫn sai, JSON/SSE, reset theo request; `openapi.json` có mô tả header |
| Định dạng / whitespace | Đạt trong phạm vi | rustfmt các file backend thay đổi và `git diff --check` |

### Giới hạn nghiệm thu

Đây là smoke matrix một lần lặp mỗi ô, không chứng minh độ tin cậy trên mọi tác vụ. Tỷ lệ calls tính trên calls được trả về, không tính output bị từ chối. Số retry chỉ đếm lần adapter yêu cầu sửa output tool; SDK retries tắt và không tính failover profile. App debug hiện không yêu cầu API key mặc định; auth được kiểm chứng ở phiên gateway riêng có auth bật, không tuyên bố app dev đang bật auth.

Một lượt đo trước đó bị ngắt sau 12 ca đạt vì API ngừng phục vụ (1 ca lỗi kết nối, 3 ca chưa chạy). Đã lưu riêng kết quả gián đoạn và chạy lại đầy đủ 16 ca đạt sau khi API hoạt động. Không gộp các lượt để nâng số mẫu. Runner stdio riêng vẫn có thể bị DNS preflight chặn; các số liệu live ở đây đến từ HTTP app đang chạy.

## Tài liệu đối chiếu

- [OpenAI function calling](https://developers.openai.com/api/docs/guides/function-calling)
- [OpenAI Chat API reference](https://developers.openai.com/api/reference/resources/chat)
