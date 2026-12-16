// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The tests of the image lookup: the sequence takes the image for each
//! request from the `RecoveryImageSource`.

use super::*;

#[test]
fn pushes_the_image_of_each_index_the_device_requests() {
    let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
    let mut steps = until_activation();
    steps.extend(next_request(1, CONTINUE));
    steps.extend(push_and_activate(&FURTHER_IMAGE));
    steps.extend([
        (
            Some(recovery_status(DeviceRecoveryStatus::RecoverySuccessful, 1)),
            done(SequenceOutcome::Recovered),
        ),
        (None, done(SequenceOutcome::Recovered)),
    ]);
    let sequence = run_sequence(from_source(&source), steps);
    assert_eq!(sequence.activation_count().get(), 2);
}

#[test]
fn pushes_the_image_of_the_index_of_the_first_request() {
    // The source has an image at index 0 too, so the push of
    // `FURTHER_IMAGE` shows that the lookup takes the index of the request.
    let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
    let (mut steps, _) = until_request_read();
    steps.push((
        Some(recovery_status(
            DeviceRecoveryStatus::AwaitingRecoveryImage,
            1,
        )),
        CONTINUE,
    ));
    steps.extend(push_of(&FURTHER_IMAGE));
    run_sequence(from_source(&source), steps);
}

#[test]
fn an_unknown_index_ends_the_sequence_with_no_image_for_index() {
    let source = TestSource::new([(0, IMAGE.as_slice())]);
    let mut steps = until_activation();
    steps.extend(next_request(
        1,
        ended_with(SequenceError::NoImageForIndex(index(1))),
    ));
    steps.push((None, ended()));
    let sequence = run_sequence(from_source(&source), steps);
    assert_eq!(sequence.activation_count().get(), 1);
}

#[test]
fn a_source_that_is_not_ready_keeps_the_sequence_waiting_until_the_image_is_ready() {
    let source = TestSource::new([(0, IMAGE.as_slice())]);
    source.not_ready.set(1);
    let (mut steps, request) = until_request_read();
    steps.extend([
        (
            Some(recovery_status(
                DeviceRecoveryStatus::AwaitingRecoveryImage,
                0,
            )),
            waiting(SequenceWait::ImageNotReady(index(0))),
        ),
        (request, CONTINUE),
    ]);
    steps.extend(push());
    run_sequence(from_source(&source), steps);
}

#[test]
fn an_image_size_the_push_refuses_ends_the_sequence_with_image_size() {
    let refused = VecImage(PARTIAL_ENTRY_IMAGE.to_vec());
    let size_error = FifoImagePush::new(
        &refused,
        CMS,
        ImageSizeAlignment::ENTRY,
        FifoChunkCap::UsableCapacity,
    )
    .err()
    .expect("FifoImagePush::new refuses an image of a partial entry");
    let source = TestSource::new([(0, IMAGE.as_slice()), (1, PARTIAL_ENTRY_IMAGE.as_slice())]);
    let mut steps = until_activation();
    steps.extend(next_request(
        1,
        ended_with(SequenceError::ImageSize {
            index: index(1),
            error: size_error,
        }),
    ));
    steps.push((None, ended()));
    run_sequence(from_source(&source), steps);
}

#[test]
fn new_passes_the_alignment_to_the_push_and_ends_with_image_size() {
    // 1 entry more than the entry count of `IMAGE`, so the alignment
    // does not divide the image size.
    const ALIGNMENT_ENTRY_COUNT: u32 = IMAGE_ENTRY_COUNT + 1;
    let alignment = ImageSizeAlignment::new(FifoEntryCount::new(ALIGNMENT_ENTRY_COUNT))
        .expect("ALIGNMENT_ENTRY_COUNT is above 0");
    let refused = VecImage(IMAGE.to_vec());
    let size_error = FifoImagePush::new(&refused, CMS, alignment, FifoChunkCap::UsableCapacity)
        .err()
        .expect("FifoImagePush::new refuses an image below the alignment");
    let source = TestSource::new([(0, IMAGE.as_slice())]);
    let (mut steps, request) = until_request_read();
    steps.extend([
        (
            request,
            ended_with(SequenceError::ImageSize {
                index: index(0),
                error: size_error,
            }),
        ),
        (None, ended()),
    ]);
    let sequence = RecoverySequence::new(
        &source,
        CMS,
        alignment,
        FifoChunkCap::UsableCapacity,
        TEST_MAX_ACTIVATION_COUNT,
    );
    run_sequence(sequence, steps);
}

#[test]
fn a_request_after_the_max_activation_count_ends_the_sequence_with_activation_limit() {
    let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
    let mut steps = until_activation();
    steps.extend(next_request(
        1,
        ended_with(SequenceError::ActivationLimit(index(1))),
    ));
    steps.push((None, ended()));
    let sequence = run_sequence(
        from_source_with(
            &source,
            FifoChunkCap::UsableCapacity,
            MaxActivationCount::new(1),
        ),
        steps,
    );
    assert_eq!(sequence.activation_count().get(), 1);
}

#[test]
fn a_repeated_request_counts_toward_the_limit_and_ends_with_activation_limit() {
    // The Device requests index 0 after each activation, so only the
    // limit ends the sequence.
    let source = TestSource::new([(0, IMAGE.as_slice())]);
    let mut steps = until_activation();
    for _ in 1..TEST_MAX_ACTIVATION_COUNT.get() {
        steps.extend(next_request(0, CONTINUE));
        steps.extend(push_and_activate(&IMAGE));
    }
    steps.extend(next_request(
        0,
        ended_with(SequenceError::ActivationLimit(index(0))),
    ));
    steps.push((None, ended()));
    let sequence = run_sequence(from_source(&source), steps);
    assert_eq!(
        sequence.activation_count().get(),
        TEST_MAX_ACTIVATION_COUNT.get()
    );
}

#[test]
fn a_limit_of_0_refuses_the_first_request_with_activation_limit_before_the_lookup() {
    let ready = TestSource::new([(0, IMAGE.as_slice())]);
    let not_ready = TestSource::new([(0, IMAGE.as_slice())]);
    not_ready.not_ready.set(1);
    let sequences = [
        from_source_with(
            &ready,
            FifoChunkCap::UsableCapacity,
            MaxActivationCount::new(0),
        ),
        from_source_with(
            &not_ready,
            FifoChunkCap::UsableCapacity,
            MaxActivationCount::new(0),
        ),
    ];
    for sequence in sequences {
        let (mut steps, request) = until_request_read();
        steps.extend([
            (
                request,
                ended_with(SequenceError::ActivationLimit(index(0))),
            ),
            (None, ended()),
        ]);
        run_sequence(sequence, steps);
    }
}

#[test]
fn awaiting_image_without_recovery_mode_after_the_activation_starts_no_push() {
    let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
    let mut steps = until_activation();
    steps.extend([
        (
            Some(recovery_status(
                DeviceRecoveryStatus::AwaitingRecoveryImage,
                1,
            )),
            CONTINUE,
        ),
        (
            Some(device_status_no_error(ReportedState::StatusPending)),
            waiting(SequenceWait::Activate(ReportedState::StatusPending)),
        ),
        (
            Some(recovery_status(
                DeviceRecoveryStatus::AwaitingRecoveryImage,
                1,
            )),
            CONTINUE,
        ),
        (
            Some(device_status_no_error(ReportedState::RecoveryPending(
                RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
            ))),
            waiting(SequenceWait::Activate(ReportedState::RecoveryPending(
                RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
            ))),
        ),
    ]);
    let sequence = run_sequence(from_source(&source), steps);
    assert_eq!(sequence.activation_count().get(), 1);
}

#[test]
fn an_unknown_index_at_the_first_request_ends_the_sequence_with_no_image_for_index() {
    let source = TestSource::new([(1, FURTHER_IMAGE.as_slice())]);
    let (mut steps, request) = until_request_read();
    steps.extend([
        (
            request,
            ended_with(SequenceError::NoImageForIndex(index(0))),
        ),
        (None, ended()),
    ]);
    let sequence = run_sequence(from_source(&source), steps);
    assert_eq!(sequence.activation_count().get(), 0);
}

#[test]
fn a_source_that_is_not_ready_after_an_activation_returns_image_not_ready_and_then_pushes() {
    let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
    let sequence = run_sequence(from_source(&source), until_activation());
    source.not_ready.set(1);
    let mut steps = next_request(1, waiting(SequenceWait::ImageNotReady(index(1))));
    steps.push((
        Some(recovery_status(
            DeviceRecoveryStatus::AwaitingRecoveryImage,
            1,
        )),
        CONTINUE,
    ));
    steps.extend(push_and_activate(&FURTHER_IMAGE));
    let sequence = run_sequence(sequence, steps);
    assert_eq!(sequence.activation_count().get(), 2);
}

#[test]
fn after_image_not_ready_the_sequence_pushes_the_image_of_the_index_in_the_next_read() {
    let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
    source.not_ready.set(1);
    let (mut steps, request) = until_request_read();
    steps.extend([
        (request, waiting(SequenceWait::ImageNotReady(index(0)))),
        (
            Some(recovery_status(
                DeviceRecoveryStatus::AwaitingRecoveryImage,
                1,
            )),
            CONTINUE,
        ),
    ]);
    steps.extend(push_of(&FURTHER_IMAGE));
    run_sequence(from_source(&source), steps);
}
