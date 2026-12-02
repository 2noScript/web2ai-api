# Kết quả triển khai và kiểm thử tool calling

Ngày nghiệm thu mới nhất: 2026-12-03. Toàn bộ mục trong [checklist](OPENAI_TOOL_CALLING_CHECKLIST.md) đã được kiểm chứng trong phạm vi function tools của Chat Completions.

## HTTP qua app đang chạy

SDK gửi request HTTP thật tới `http://127.0.0.1:8088/v1`; upstream dùng profile DeepSeek của app. Không dùng mock hoặc stdio transport trong ma trận này. `/health` trả `ok`, backend Rust và 7 profile DeepSeek trước khi chạy.

Ma trận: hai model × JSON/SSE × bốn kịch bản (`named_strict`, `parallel_batch`, `auto_chain`, `tool_error_recovery`), một lần mỗi ô.

| Model | Tác vụ đạt | Calls đúng / arguments hợp lệ | Retry sửa output | Trung vị toàn tác vụ | Trung vị tới chunk tool đầu |
|---|---|---|---|---|---|
| `deepseek:deepseek-chat` | 8/8 | 14/14 | 0 | 2.973 s | 1.133 s |
| `deepseek:deepseek-reasoner` | 8/8 | 14/14 | 0 | 3.855 s | 1.663 s |

Tổng cộng 16/16 tác vụ hoàn tất, 28/28 calls chọn đúng và arguments hợp lệ, 0 lần sửa output trong 40 HTTP requests. Số liệu đo từ `x-web2ai-tool-retries`, không suy luận từ kết quả thành công. Mỗi model có 6 mẫu độ trễ tới chunk tool đầu, đo từng request tool SSE; độ trễ toàn tác vụ tính cả các lượt gửi kết quả tool. [Số liệu chi tiết](TOOL_CALLING_HTTP_RESULTS.json).

Đây là smoke matrix một lần lặp mỗi ô. Tỷ lệ calls chỉ tính calls được trả về. SDK retries tắt; counter adapter chỉ đếm lần yêu cầu sửa output tool, không tính failover profile. Các tool có tên ngẫu nhiên do client cung cấp. Kịch bản auto chain ghi và đọc lại file invoice trong thư mục tạm để xác minh thao tác thật.

## Kiểm chứng local và SDK regression

| Kiểm tra | Kết quả |
|---|---|
| Rust `cargo test --manifest-path desktop/src-tauri/Cargo.toml --lib` | 53 đạt, 1 ignored; gồm TCP test |
| SDK contract / agent local `./tests/run_tool_contract.sh` | Node 8/8; Python 20/20, gồm harness và thao tác file/subprocess thật |
| Retry counter regression | JSON/SSE: output đúng có count 0; sửa output có count 1; sửa vẫn sai trả 502/count 1; count reset theo request |
| Node SDK regression trên app dev | 8 ca nghiệp vụ đạt; ca auth không trả 401 vì debug đang bỏ auth |
| Python SDK regression trên app dev | 8 ca đạt; ca auth skip theo cấu hình |
| Node và Python auth riêng qua HTTP | Mỗi SDK 1/1 ca đạt: key sai trả 401 trên gateway cùng code bật `REQUIRE_API_KEY=true`, `DISABLE_AUTH=false`, DB snapshot; đã dọn gateway/snapshot |
| Desktop frontend build | TypeScript/Vite đạt; cảnh báo bundle lớn |
| Định dạng / whitespace | rustfmt các file backend thay đổi và `git diff --check` đạt |

Không coi kết quả auth riêng là bằng chứng app dev hiện yêu cầu API key. Các ca auth, chat, JSON, vision và session được ghi rõ cấu hình thay vì gộp thành một lượt chạy SDK 9/9 trên cùng app.

## Hành vi đã triển khai

- Function tools do client cung cấp với tên, mô tả và schema; gateway không chạy tool local.
- JSON/SSE, `tool_choice`, `parallel_tool_calls`, strict schema trong phạm vi hỗ trợ, call ID và transcript nhiều lượt.
- Tool SSE buffer và validate trước khi mở stream; lỗi output có tối đa một lượt yêu cầu sửa.
- History giữ call/result; full transcript, session, restart và failover được kiểm chứng bằng contract tests.
- Header `x-web2ai-tool-retries` theo từng HTTP request, không chia sẻ giữa session; có mô tả trong `/openapi.json` và `/docs`.
- Backend trả lỗi bind về thao tác Start/Restart, cho phép thử lại sau server failure; Gateway hiển thị lỗi thao tác.

## Các lần thử gián đoạn và giới hạn

Trước đây có lần bị chặn TCP, DNS upstream và khởi động GUI/XPC. Không tính các lần đó là đạt. Trong lượt bổ sung counter có 12 ca đạt rồi 1 ca lỗi kết nối, 3 ca chưa chạy; ngay sau lỗi, cổng 8088 không còn phục vụ. Kết quả gián đoạn được lưu riêng tại `.test-results/tool-calling/interrupted-desktop-http-*`. Sau khi API hoạt động lại, chạy lại toàn ma trận: 16/16 đạt trong 54.93 giây. Không gộp các lượt thành benchmark nhiều lần lặp.

Runner nghiệm thu stdio riêng vẫn có thể dừng ở DNS preflight; điều đó không thay thế kết quả HTTP trực tiếp qua app. Responses API, free-form/custom tools, provider built-in tools và các tính năng ngoài phạm vi vẫn không được tuyên bố hỗ trợ. Xem [hướng dẫn](TOOL_CALLING.md).
