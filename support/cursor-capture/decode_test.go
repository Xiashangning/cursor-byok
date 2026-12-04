// decode_test.go 验证 capture 自有的一元、Bidi 与 RunSSE 解码路由。
package main

import (
	"encoding/binary"
	"encoding/hex"
	"strings"
	"testing"

	agentv1 "github.com/leookun/cursor-byok/cursor-proto/gen/agent/v1"
	aiserverv1 "github.com/leookun/cursor-byok/cursor-proto/gen/aiserver/v1"
	captureagent "github.com/leookun/cursor-byok/cursor-proto/gen/capture/agent/v1"
	captureaiserver "github.com/leookun/cursor-byok/cursor-proto/gen/capture/aiserver/v1"
	"google.golang.org/protobuf/proto"
)

func TestUnaryCaptureRoutes(t *testing.T) {
	cases := []struct {
		path     string
		request  proto.Message
		response proto.Message
		kind     string
	}{
		{
			serverGetConfigPath,
			&captureaiserver.GetServerConfigRequest{},
			&captureaiserver.GetServerConfigResponse{ConfigVersion: "fixture-config"},
			"get_server_config",
		},
		{
			aiAvailableModelsPath,
			&captureaiserver.AvailableModelsRequest{},
			&captureaiserver.AvailableModelsResponse{ModelNames: []string{"fixture-model"}},
			"available_models",
		},
		{
			aiGetDefaultModelPath,
			&captureaiserver.GetDefaultModelRequest{},
			&captureaiserver.GetDefaultModelResponse{},
			"get_default_model",
		},
		{
			aiDefaultModelNudgeDataPath,
			&captureaiserver.GetDefaultModelNudgeDataRequest{},
			&captureaiserver.GetDefaultModelNudgeDataResponse{},
			"get_default_model_nudge_data",
		},
		{
			commitMessagePath,
			&captureaiserver.WriteGitCommitMessageRequest{Diffs: []string{"diff --git a b"}},
			&captureaiserver.WriteGitCommitMessageResponse{CommitMessage: "fixture commit"},
			"write_git_commit_message",
		},
		{
			agentGetUsableModelsPath,
			&captureagent.GetUsableModelsRequest{},
			&captureagent.GetUsableModelsResponse{},
			"get_usable_models",
		},
	}
	for _, tc := range cases {
		request, err := proto.Marshal(tc.request)
		if err != nil {
			t.Fatal(err)
		}
		if !decodesUnaryRequest(tc.path) {
			t.Fatalf("%s: request is not decodable", tc.path)
		}
		requestJSON, _, _, _, err := decodeUnaryRequest(tc.path, request)
		if err != nil || requestJSON == "" {
			t.Fatalf("%s: request decode failed: %v %q", tc.path, err, requestJSON)
		}

		response, err := proto.Marshal(tc.response)
		if err != nil {
			t.Fatal(err)
		}
		if !decodesUnaryResponse(tc.path) {
			t.Fatalf("%s: response is not decodable", tc.path)
		}
		responseJSON, responseKind, err := decodeUnaryResponse(tc.path, response)
		if err != nil || responseJSON == "" {
			t.Fatalf("%s: response decode failed: %v %q", tc.path, err, responseJSON)
		}
		if !strings.Contains(responseKind, tc.kind) {
			t.Fatalf("%s: response kind %q does not contain %q", tc.path, responseKind, tc.kind)
		}
	}
}

func TestUnknownUnaryPathIsNotDecoded(t *testing.T) {
	const path = "/aiserver.v1.UnknownService/Unknown"
	if decodesUnaryRequest(path) || decodesUnaryResponse(path) {
		t.Fatalf("unknown path %s is treated as decodable", path)
	}
	requestJSON, _, _, _, err := decodeUnaryRequest(path, []byte{0x08, 0x01})
	if err != nil || requestJSON != "" {
		t.Fatalf("unknown request decoded: %v %q", err, requestJSON)
	}
	responseJSON, _, err := decodeUnaryResponse(path, []byte{0x08, 0x01})
	if err != nil || responseJSON != "" {
		t.Fatalf("unknown response decoded: %v %q", err, responseJSON)
	}
}

func TestBidiAppendDecodesInnerClientMessage(t *testing.T) {
	conversation := "fixture-conversation"
	inner, err := proto.Marshal(&agentv1.AgentClientMessage{
		Message: &agentv1.AgentClientMessage_RunRequest{
			RunRequest: &agentv1.AgentRunRequest{ConversationId: &conversation},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	request, err := proto.Marshal(&aiserverv1.BidiAppendRequest{Data: hex.EncodeToString(inner)})
	if err != nil {
		t.Fatal(err)
	}
	decoded, kind, requestID, conversationID, err := decodeUnaryRequest(bidiAppendPath, request)
	if err != nil {
		t.Fatal(err)
	}
	if kind != "run_request" || conversationID != "fixture-conversation" || requestID != "" {
		t.Fatalf("unexpected bidi append view: kind=%q request=%q conversation=%q", kind, requestID, conversationID)
	}
	for _, want := range []string{"agent_client_kind", "agent_client_message", "fixture-conversation"} {
		if !strings.Contains(decoded, want) {
			t.Fatalf("bidi append JSON missing %q:\n%s", want, decoded)
		}
	}
}

func TestPollStreamTypesAndFrames(t *testing.T) {
	for _, path := range []string{runPollPath, bidiPollPath} {
		if got := streamingRequestMessageType(path); got != "aiserver.v1.BidiPollRequest" {
			t.Fatalf("%s request type = %q", path, got)
		}
		if got := streamingResponseMessageType(path); got != "aiserver.v1.BidiPollResponse" {
			t.Fatalf("%s response type = %q", path, got)
		}
	}
	if newMessage("aiserver.v1.BidiPollRequest") == nil || newMessage("aiserver.v1.BidiPollResponse") == nil {
		t.Fatal("poll message types are not registered")
	}

	payload, err := proto.Marshal(&aiserverv1.BidiPollResponse{Seqno: 7, Data: "fixture-frame"})
	if err != nil {
		t.Fatal(err)
	}
	frames, err := decodeStoredConnectFrames(hex.EncodeToString(connectFrame(payload)), "aiserver.v1.BidiPollResponse", "")
	if err != nil {
		t.Fatal(err)
	}
	if len(frames) != 1 || !strings.Contains(frames[0].JSON, "fixture-frame") {
		t.Fatalf("poll frame was not decoded: %+v", frames)
	}
}

// connectFrame 生成一条未压缩的 Connect 五字节帧。
func connectFrame(payload []byte) []byte {
	frame := make([]byte, 5+len(payload))
	binary.BigEndian.PutUint32(frame[1:5], uint32(len(payload)))
	copy(frame[5:], payload)
	return frame
}

func TestRunSSEFrames(t *testing.T) {
	if got := streamingRequestMessageType(runSSEPath); got != "aiserver.v1.BidiRequestId" {
		t.Fatalf("RunSSE request type = %q", got)
	}
	if got := streamingResponseMessageType(runSSEPath); got != "agent.v1.AgentServerMessage" {
		t.Fatalf("RunSSE response type = %q", got)
	}
	if streamingRequestMessageType("/agent.v1.AgentService/Unknown") != "" ||
		streamingResponseMessageType("/agent.v1.AgentService/Unknown") != "" {
		t.Fatal("unknown path has a streaming decoder")
	}
	if newMessage("aiserver.v1.BidiRequestId") == nil || newMessage("agent.v1.AgentServerMessage") == nil {
		t.Fatal("RunSSE message types are not registered")
	}

	requestPayload, err := proto.Marshal(&aiserverv1.BidiRequestId{RequestId: "fixture-run-sse"})
	if err != nil {
		t.Fatal(err)
	}
	requestFrames, err := decodeStoredConnectFrames(
		hex.EncodeToString(connectFrame(requestPayload)), "aiserver.v1.BidiRequestId", "")
	if err != nil {
		t.Fatal(err)
	}
	if len(requestFrames) != 1 {
		t.Fatalf("RunSSE request produced %d frames", len(requestFrames))
	}
	requestFrame := requestFrames[0]
	if requestFrame.MessageType != "aiserver.v1.BidiRequestId" || requestFrame.RequestID != "fixture-run-sse" {
		t.Fatalf("unexpected RunSSE request frame: %+v", requestFrame)
	}
	if requestFrame.Error != "" || !strings.Contains(requestFrame.JSON, "fixture-run-sse") {
		t.Fatalf("RunSSE request frame JSON missing request id: %+v", requestFrame)
	}

	responsePayload, err := proto.Marshal(&agentv1.AgentServerMessage{
		Message: &agentv1.AgentServerMessage_InteractionUpdate{
			InteractionUpdate: &agentv1.InteractionUpdate{
				Message: &agentv1.InteractionUpdate_TextDelta{
					TextDelta: &agentv1.TextDeltaUpdate{Text: "fixture-text"},
				},
			},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	responseFrames, err := decodeStoredConnectFrames(
		hex.EncodeToString(connectFrame(responsePayload)), "agent.v1.AgentServerMessage", "")
	if err != nil {
		t.Fatal(err)
	}
	if len(responseFrames) != 1 {
		t.Fatalf("RunSSE response produced %d frames", len(responseFrames))
	}
	responseFrame := responseFrames[0]
	if responseFrame.MessageType != "agent.v1.AgentServerMessage" || responseFrame.Kind != "interaction_update" {
		t.Fatalf("unexpected RunSSE response frame: %+v", responseFrame)
	}
	if responseFrame.Error != "" || !strings.Contains(responseFrame.JSON, "fixture-text") {
		t.Fatalf("RunSSE response frame JSON missing fixture text: %+v", responseFrame)
	}

	badFrames, err := decodeStoredConnectFrames(
		hex.EncodeToString(connectFrame([]byte{0xff, 0xff, 0xff})), "aiserver.v1.BidiRequestId", "")
	if err != nil {
		t.Fatal(err)
	}
	if len(badFrames) != 1 || badFrames[0].Error == "" || badFrames[0].JSON != "" {
		t.Fatalf("invalid RunSSE request payload was not reported: %+v", badFrames)
	}

	truncatedFrames, err := decodeStoredConnectFrames(
		hex.EncodeToString([]byte{0, 0, 0, 0, 10, 0x08}), "agent.v1.AgentServerMessage", "")
	if err != nil {
		t.Fatal(err)
	}
	if len(truncatedFrames) != 1 || truncatedFrames[0].Error == "" {
		t.Fatalf("truncated RunSSE frame was not reported: %+v", truncatedFrames)
	}

	exchange := &Exchange{
		ExchangeSummary: ExchangeSummary{Path: runSSEPath, State: "completed"},
		Request:         Payload{RawHex: hex.EncodeToString(connectFrame(requestPayload))},
		Response:        Payload{RawHex: hex.EncodeToString(connectFrame(responsePayload))},
	}
	if !hydrateStoredExchange(exchange) {
		t.Fatal("stored RunSSE exchange was not hydrated")
	}
	if exchange.RequestID != "fixture-run-sse" || exchange.FrameCount != 1 || exchange.ResponseKind != "interaction_update" {
		t.Fatalf("unexpected stored RunSSE hydration: %+v", exchange.ExchangeSummary)
	}
}
