use oot_platform_support::android_thread_name::{
    is_printable_ascii_thread_byte, sanitize_thread_name, sanitize_thread_name_bytes,
    ThreadNameError, LINUX_THREAD_NAME_BUF_LEN, MAX_LINUX_THREAD_NAME_BYTES,
    THREAD_NAME_REPLACEMENT_BYTE,
};

#[test]
fn rejects_empty_input_and_preserves_short_printable_ascii_names() {
    assert_eq!(sanitize_thread_name(""), Err(ThreadNameError::Empty));
    assert_eq!(sanitize_thread_name_bytes(b""), Err(ThreadNameError::Empty));

    let name = sanitize_thread_name("vk-worker-0").unwrap();
    assert!(!name.is_empty());
    assert_eq!(name.len(), 11);
    assert_eq!(name.as_str(), "vk-worker-0");
    assert_eq!(name.to_string(), "vk-worker-0");
    assert_eq!(name.as_c_str().to_bytes(), b"vk-worker-0");
    assert_eq!(name.as_bytes_with_nul(), b"vk-worker-0\0");
    assert_eq!(name.as_fixed_bytes(), b"vk-worker-0\0\0\0\0\0");
}

#[test]
fn truncates_overlong_names_to_15_bytes_plus_trailing_nul() {
    assert_eq!(LINUX_THREAD_NAME_BUF_LEN, 16);
    assert_eq!(MAX_LINUX_THREAD_NAME_BYTES, 15);

    let exact_15 = sanitize_thread_name("123456789012345").unwrap();
    assert_eq!(exact_15.len(), 15);
    assert_eq!(exact_15.as_str(), "123456789012345");
    assert_eq!(exact_15.as_fixed_bytes()[15], 0);

    let overlong = sanitize_thread_name("0x1001 main thread").unwrap();
    assert_eq!(overlong.len(), 15);
    assert_eq!(overlong.as_str(), "0x1001 main thr");
    assert_eq!(overlong.as_fixed_bytes(), b"0x1001 main thr\0");
    assert_eq!(overlong.as_c_str().to_bytes().len(), 15);
}

#[test]
fn replaces_control_interior_nul_and_non_ascii_bytes_for_mediatek_comm_readers() {
    assert!(!is_printable_ascii_thread_byte(0x00));
    assert!(!is_printable_ascii_thread_byte(0x1F));
    assert!(is_printable_ascii_thread_byte(0x20));
    assert!(is_printable_ascii_thread_byte(0x7E));
    assert!(!is_printable_ascii_thread_byte(0x7F));
    assert!(!is_printable_ascii_thread_byte(0x80));
    assert_eq!(THREAD_NAME_REPLACEMENT_BYTE, b'_');

    let sanitized = sanitize_thread_name_bytes(b"a\0b\nc\td\x7fe\x80\xff!~ ").unwrap();
    assert_eq!(sanitized.as_str(), "a_b_c_d_e__!~ ");
    assert_eq!(sanitized.len(), 14);
    assert_eq!(sanitized.as_c_str().to_bytes(), b"a_b_c_d_e__!~ ");
    assert!(sanitized
        .as_bytes()
        .iter()
        .all(|&b| is_printable_ascii_thread_byte(b)));
    assert!(sanitized.as_fixed_bytes()[14..].iter().all(|&b| b == 0));

    let utf8_multibyte = sanitize_thread_name("audio-é-1").unwrap();
    assert_eq!(utf8_multibyte.as_str(), "audio-__-1");
}
