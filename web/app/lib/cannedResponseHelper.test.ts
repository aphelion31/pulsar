import { describe, expect, test } from "bun:test";
import {
  adaptCannedResponse,
  getCannedAttachments,
  groupCannedResponses,
  uniqueBySignedId,
} from "./cannedResponseHelper";
import type { CannedFile } from "./api";

const pdfFile: CannedFile = {
  signed_id: "signed-pdf",
  filename: "guide.pdf",
  content_type: "application/pdf",
  byte_size: 1024,
  file_url: "/rails/active_storage/blobs/redirect/signed-pdf/guide.pdf",
};

describe("cannedResponseHelper", () => {
  test("rich channels keep inline images in body and attach compatible files", () => {
    const res = getCannedAttachments(
      {
        content: "Hello ![pic](/rails/active_storage/blobs/redirect/img-1/photo.jpg?cw_image_height=24px)",
        files: [pdfFile],
      },
      { channelType: "Channel::Email" },
    );
    expect(res.images.length).toBe(0);
    expect(res.sentFiles).toEqual([pdfFile]);
    expect(res.blockedFiles.length).toBe(0);
    expect(res.attachments).toEqual([pdfFile]);
  });

  test("non-rich channels extract inline active_storage images and deduplicate overlaps", () => {
    const inlineDup: CannedFile = {
      signed_id: "img-1",
      filename: "photo.jpg",
      content_type: "image/jpeg",
      byte_size: 2048,
      file_url: "/rails/active_storage/blobs/redirect/img-1/photo.jpg",
    };
    const res = getCannedAttachments(
      {
        content:
          "![a](/rails/active_storage/blobs/redirect/img-1/photo.jpg?cw_image_height=24px) ![b](/rails/active_storage/blobs/proxy/img-1/photo.jpg)",
        files: [inlineDup, pdfFile],
      },
      { channelType: "Channel::Whatsapp" },
    );
    expect(res.images.length).toBe(1);
    expect(res.images[0].content_type).toBe("image/jpeg");
    expect(res.attachments.map((a) => a.signed_id)).toEqual(["img-1", "signed-pdf"]);
  });

  test("sms blocks attached files and reports them in blockedFiles", () => {
    const res = getCannedAttachments({ content: "Hi", files: [pdfFile] }, { channelType: "Channel::Sms" });
    expect(res.attachments.length).toBe(0);
    expect(res.blockedFiles).toEqual([pdfFile]);
  });

  test("null channel disables preview attachments", () => {
    const adapted = adaptCannedResponse({ content: "Hi", files: [pdfFile] }, null);
    expect(adapted.attachments.length).toBe(0);
    expect(uniqueBySignedId([pdfFile, pdfFile]).length).toBe(1);
  });

  test("groups personal responses before shared and picks exact shortcode index (#16985)", () => {
    const { items, defaultSelectedIndex } = groupCannedResponses(
      [
        { short_code: "thanks-shared", visibility: "shared" },
        { short_code: "thanks", visibility: "personal" },
        { short_code: "hello", visibility: "shared" },
      ],
      "thanks",
    );
    expect(items.map((i) => i.short_code)).toEqual(["thanks", "thanks-shared", "hello"]);
    expect(defaultSelectedIndex).toBe(0);

    const exactShared = groupCannedResponses(
      [
        { short_code: "mine", visibility: "personal" },
        { short_code: "hello", visibility: "shared" },
      ],
      "HELLO",
    );
    expect(exactShared.defaultSelectedIndex).toBe(1);
  });
});
