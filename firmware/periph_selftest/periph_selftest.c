/**
 * @file    periph_selftest.c
 * @brief   Self-test firmware for devkit-mpc5744p that makes eTimer_0,
 *          STM_0, FCCU, CRC_0 and DMA_0 visible on header pins.
 * @details The qemu-sil harness sees board pins only; it never reads chip
 *          registers. This image exercises each peripheral and reports the
 *          result on a header pin, so a scenario can check every one:
 *
 *          | Pin   | Pad | Peripheral | What the pin shows                   |
 *          |-------|-----|------------|--------------------------------------|
 *          | J5-1  | PA0 | eTimer_0   | PWM from channel 0, 16 kHz, 1/3 high |
 *          | J1-6  | PA5 | STM_0      | Toggles on each channel 0 compare,   |
 *          |       |     |            | 1 ms apart: 500 Hz, 50 % duty        |
 *          | J1-8  | PA6 | CRC_0      | High if CRC-32 and CRC-CCITT of      |
 *          |       |     |            | "123456789" match the check values   |
 *          | J1-10 | PA7 | DMA_0      | High if a 64-byte memory-to-memory   |
 *          |       |     |            | transfer on channel 0 copied exactly |
 *          | J1-12 | PA8 | FCCU       | Follows NCF_S0[3], the status of the |
 *          |       |     |            | harness fault input fccu:ncf:3       |
 *
 *          Inputs:  fccu:ncf:3 from the harness (FAULT stuck_high / none).
 *          Outputs: the five pins above.
 *          Startup, the INTC vector table and the SWT_0 disable come from
 *          tests/e200/devkit_crt0.S of the QEMU e200 fork, linked with
 *          tests/e200/devkit.ld. No interrupts are used: STM_0 and FCCU are
 *          polled in the main loop.
 *
 *          Register layouts cite MPC5744PRM Rev. 6: SIUL2 16.2, eTimer
 *          39.3, STM 42, eDMA 22, CRC 67.5, FCCU 69 (RM Addendum Rev. 2
 *          chapter 3), MC_CGM 27.3.
 *
 *          Logging deviation: bare-metal image with no console; results
 *          go to pins, so the LOG_* level macros do not apply.
 *
 *          History: version control, git log -- firmware/periph_selftest
 *
 * SPDX-License-Identifier: GPL-2.0-or-later
 */

#include <stdint.h>

/** Register access: every access reaches the bus, in order. */
#define PST_REG32(a) (*(volatile uint32_t *)(uintptr_t)(a))
#define PST_REG16(a) (*(volatile uint16_t *)(uintptr_t)(a))
#define PST_REG8(a)  (*(volatile uint8_t *)(uintptr_t)(a))

/* SIUL2 (16.2.11, 16.2.13) */
#define PST_SIUL2         0xFFFC0000UL
#define PST_MSCR(n)       (PST_SIUL2 + 0x240UL + (4UL * (uint32_t)(n)))
#define PST_GPDO(n)       (PST_SIUL2 + 0x1300UL + (uint32_t)(n))
#define PST_MSCR_OBE      0x02000000UL
#define PST_MSCR_SSS_ALT1 0x00000001UL

/* Pads (Table 4-7: PA0 is pad 0) */
#define PST_PAD_ETIMER 0U /* PA0, J5-1, ETC0 of eTimer_0 at SSS 1 */
#define PST_PAD_STM    5U /* PA5, J1-6 */
#define PST_PAD_CRC    6U /* PA6, J1-8 */
#define PST_PAD_DMA    7U /* PA7, J1-10 */
#define PST_PAD_FCCU   8U /* PA8, J1-12 */

/* MC_CGM auxiliary clock 0 (27.3): IRCOSC, divider 0 on -> MOTC_CLK */
#define PST_CGM_AC0_SC  0xFFFB0800UL
#define PST_CGM_AC0_DC0 0xFFFB0808UL
#define PST_CGM_DC_DE   0x80000000UL

/* eTimer_0 channel 0 (39.3) */
#define PST_ETIMER0            0xFBC20000UL
#define PST_ETIMER_COMP1       (PST_ETIMER0 + 0x00UL)
#define PST_ETIMER_COMP2       (PST_ETIMER0 + 0x02UL)
#define PST_ETIMER_LOAD        (PST_ETIMER0 + 0x08UL)
#define PST_ETIMER_CTRL1       (PST_ETIMER0 + 0x0EUL)
#define PST_ETIMER_CTRL2       (PST_ETIMER0 + 0x10UL)
#define PST_ETIMER_CTRL1_PWM   0x3840U /* count MOTC_CLK / 1, LENGTH */
#define PST_ETIMER_CTRL2_PWM   0x8004U /* OEN, alternate compares */
#define PST_ETIMER_LOW_COUNTS  666U    /* 16 MHz / (666 + 334) = 16 kHz */
#define PST_ETIMER_HIGH_COUNTS 334U

/* STM_0 (42): CR, CNT, channel 0 CCR/CIR/CMP; module clock 40 MHz */
#define PST_STM0             0xFC068000UL
#define PST_STM_CR           (PST_STM0 + 0x00UL)
#define PST_STM_CCR0         (PST_STM0 + 0x10UL)
#define PST_STM_CIR0         (PST_STM0 + 0x14UL)
#define PST_STM_CMP0         (PST_STM0 + 0x18UL)
#define PST_STM_CR_TEN       0x00000001UL
#define PST_STM_CCR_CEN      0x00000001UL
#define PST_STM_CIR_CIF      0x00000001UL
#define PST_STM_TICKS_PER_MS 40000UL

/* CRC_0 context 1 (67.5) */
#define PST_CRC0                  0xFFF64000UL
#define PST_CRC_CFG(c)            (PST_CRC0 + (0x10UL * (uint32_t)(c)) + 0x0UL)
#define PST_CRC_INP(c)            (PST_CRC0 + (0x10UL * (uint32_t)(c)) + 0x4UL)
#define PST_CRC_CSTAT(c)          (PST_CRC0 + (0x10UL * (uint32_t)(c)) + 0x8UL)
#define PST_CRC_OUTP(c)           (PST_CRC0 + (0x10UL * (uint32_t)(c)) + 0xCUL)
#define PST_CRC_CFG_INV           0x01UL
#define PST_CRC_CFG_SWAP          0x02UL
#define PST_CRC_CFG_CCITT         0x00UL
#define PST_CRC_CFG_CRC32         0x04UL
#define PST_CRC_CFG_SWAP_BYTEWISE 0x20UL
#define PST_CRC32_CHECK           0xCBF43926UL /* CRC-32/ISO-HDLC of "123456789" */
#define PST_CCITT_CHECK           0x000029B1UL /* CRC-16/CCITT-FALSE of "123456789" */

/* DMA_0 (22): channel 0 TCD */
#define PST_DMA0           0xFC0A0000UL
#define PST_DMA_TCD0       (PST_DMA0 + 0x1000UL)
#define PST_DMA_SADDR      (PST_DMA_TCD0 + 0x00UL)
#define PST_DMA_ATTR       (PST_DMA_TCD0 + 0x04UL)
#define PST_DMA_SOFF       (PST_DMA_TCD0 + 0x06UL)
#define PST_DMA_NBYTES     (PST_DMA_TCD0 + 0x08UL)
#define PST_DMA_SLAST      (PST_DMA_TCD0 + 0x0CUL)
#define PST_DMA_DADDR      (PST_DMA_TCD0 + 0x10UL)
#define PST_DMA_CITER      (PST_DMA_TCD0 + 0x14UL)
#define PST_DMA_DOFF       (PST_DMA_TCD0 + 0x16UL)
#define PST_DMA_DLAST      (PST_DMA_TCD0 + 0x18UL)
#define PST_DMA_BITER      (PST_DMA_TCD0 + 0x1CUL)
#define PST_DMA_CSR        (PST_DMA_TCD0 + 0x1EUL)
#define PST_DMA_ATTR_32_32 0x0202U
#define PST_DMA_CSR_START  0x0001U
#define PST_DMA_CSR_DONE   0x0080U
#define PST_DMA_LEN        64U
#define PST_DMA_POLL_LIMIT 100000UL

/* FCCU (Addendum 3.8.6) */
#define PST_FCCU             0xFBF58000UL
#define PST_FCCU_NCF_S0      (PST_FCCU + 0x080UL)
#define PST_FCCU_NCF_HARNESS 3U

/** Status: success. */
#define PST_OK 0
/** Status: the peripheral gave a wrong result. */
#define PST_ERR_MISMATCH (-1)
/** Status: the peripheral did not finish in time. */
#define PST_ERR_TIMEOUT (-2)

/** Source and destination of the DMA test, word aligned. */
static uint32_t pst_dma_src[PST_DMA_LEN / 4U];
static uint32_t pst_dma_dst[PST_DMA_LEN / 4U];

/** The CRC check string, as the CRC tests feed it. */
static const uint8_t pst_crc_input[9] = {0x31U, 0x32U, 0x33U, 0x34U, 0x35U,
                                         0x36U, 0x37U, 0x38U, 0x39U};

/**
 * @brief  Make a pad a GPIO output at a level.
 * @param  pad    SIUL2 pad number.
 * @param  level  0 low, 1 high.
 */
static void pst_gpio_out(uint32_t pad, uint8_t level)
{
    PST_REG8(PST_GPDO(pad)) = level;
    PST_REG32(PST_MSCR(pad)) = PST_MSCR_OBE;
}

/**
 * @brief  Run eTimer_0 channel 0 as a variable-frequency PWM on J5-1.
 */
static void pst_etimer_start(void)
{
    PST_REG32(PST_CGM_AC0_SC) = 0UL;
    PST_REG32(PST_CGM_AC0_DC0) = PST_CGM_DC_DE;
    PST_REG16(PST_ETIMER_COMP1) = (uint16_t)(PST_ETIMER_LOW_COUNTS - 1U);
    PST_REG16(PST_ETIMER_COMP2) = (uint16_t)(PST_ETIMER_HIGH_COUNTS - 1U);
    PST_REG16(PST_ETIMER_LOAD) = 0U;
    PST_REG16(PST_ETIMER_CTRL2) = PST_ETIMER_CTRL2_PWM;
    PST_REG32(PST_MSCR(PST_PAD_ETIMER)) = PST_MSCR_OBE | PST_MSCR_SSS_ALT1;
    PST_REG16(PST_ETIMER_CTRL1) = PST_ETIMER_CTRL1_PWM;
}

/**
 * @brief  Start STM_0 with channel 0 matching 1 ms from now.
 */
static void pst_stm_start(void)
{
    PST_REG32(PST_STM_CMP0) = PST_STM_TICKS_PER_MS;
    PST_REG32(PST_STM_CIR0) = PST_STM_CIR_CIF;
    PST_REG32(PST_STM_CCR0) = PST_STM_CCR_CEN;
    PST_REG32(PST_STM_CR) = PST_STM_CR_TEN; /* CPS 0: 40 MHz */
}

/**
 * @brief  On a channel 0 match, move the compare 1 ms on and toggle J1-6.
 * @param  level  In/out: the level J1-6 has.
 */
static void pst_stm_poll(uint8_t *level)
{
    if ((PST_REG32(PST_STM_CIR0) & PST_STM_CIR_CIF) != 0UL) {
        PST_REG32(PST_STM_CIR0) = PST_STM_CIR_CIF;
        PST_REG32(PST_STM_CMP0) =
            PST_REG32(PST_STM_CMP0) + PST_STM_TICKS_PER_MS;
        *level = (uint8_t)(1U - *level);
        PST_REG8(PST_GPDO(PST_PAD_STM)) = *level;
    }
}

/**
 * @brief  Feed the check string to a CRC_0 context and read the result.
 * @param  ctx   Context number, 0 to 2.
 * @param  cfg   CRC_CFGn value.
 * @param  seed  CRC_CSTATn seed.
 * @return CRC_OUTPn after the nine bytes.
 */
static uint32_t pst_crc_run(uint32_t ctx, uint32_t cfg, uint32_t seed)
{
    uint32_t i;

    PST_REG32(PST_CRC_CFG(ctx)) = cfg;
    PST_REG32(PST_CRC_CSTAT(ctx)) = seed;
    for (i = 0U; i < (uint32_t)sizeof(pst_crc_input); i++) {
        PST_REG8(PST_CRC_INP(ctx)) = pst_crc_input[i];
    }
    return PST_REG32(PST_CRC_OUTP(ctx));
}

/**
 * @brief  Check CRC-32 and CRC-CCITT of "123456789" on CRC_0.
 * @return PST_OK if both match; PST_ERR_MISMATCH otherwise.
 */
static int pst_crc_test(void)
{
    int status = PST_OK;
    uint32_t crc32;
    uint32_t ccitt;

    crc32 = pst_crc_run(0U,
                        PST_CRC_CFG_CRC32 | PST_CRC_CFG_SWAP_BYTEWISE |
                            PST_CRC_CFG_SWAP | PST_CRC_CFG_INV,
                        0xFFFFFFFFUL);
    ccitt = pst_crc_run(1U, PST_CRC_CFG_CCITT, 0x0000FFFFUL);
    if ((crc32 != PST_CRC32_CHECK) ||
        ((ccitt & 0x0000FFFFUL) != PST_CCITT_CHECK)) {
        status = PST_ERR_MISMATCH;
    }
    return status;
}

/**
 * @brief  Copy 64 bytes memory to memory on DMA_0 channel 0 and compare.
 * @return PST_OK if the copy is exact; PST_ERR_TIMEOUT if DONE never set;
 *         PST_ERR_MISMATCH if a word differs.
 */
static int pst_dma_test(void)
{
    int status = PST_OK;
    uint32_t i;
    uint32_t polls = 0UL;

    for (i = 0U; i < (PST_DMA_LEN / 4U); i++) {
        pst_dma_src[i] = 0xA5000000UL + i;
        pst_dma_dst[i] = 0UL;
    }
    PST_REG32(PST_DMA_SADDR) = (uint32_t)(uintptr_t)pst_dma_src;
    PST_REG16(PST_DMA_ATTR) = PST_DMA_ATTR_32_32;
    PST_REG16(PST_DMA_SOFF) = 4U;
    PST_REG32(PST_DMA_NBYTES) = PST_DMA_LEN;
    PST_REG32(PST_DMA_SLAST) = 0UL;
    PST_REG32(PST_DMA_DADDR) = (uint32_t)(uintptr_t)pst_dma_dst;
    PST_REG16(PST_DMA_CITER) = 1U;
    PST_REG16(PST_DMA_DOFF) = 4U;
    PST_REG32(PST_DMA_DLAST) = 0UL;
    PST_REG16(PST_DMA_BITER) = 1U;
    PST_REG16(PST_DMA_CSR) = PST_DMA_CSR_START;

    while (((PST_REG16(PST_DMA_CSR) & PST_DMA_CSR_DONE) == 0U) &&
           (polls < PST_DMA_POLL_LIMIT)) {
        polls++;
    }
    if (polls >= PST_DMA_POLL_LIMIT) {
        status = PST_ERR_TIMEOUT;
    } else {
        for (i = 0U; i < (PST_DMA_LEN / 4U); i++) {
            if (pst_dma_dst[i] != pst_dma_src[i]) {
                status = PST_ERR_MISMATCH;
            }
        }
    }
    return status;
}

/**
 * @brief  Run the one-shot tests, start the timers, then poll forever.
 * @return Does not return.
 */
int main(void)
{
    uint8_t stm_level = 0U;
    uint8_t fccu_level;

    pst_gpio_out(PST_PAD_STM, 0U);
    pst_gpio_out(PST_PAD_CRC, 0U);
    pst_gpio_out(PST_PAD_DMA, 0U);
    pst_gpio_out(PST_PAD_FCCU, 0U);

    PST_REG8(PST_GPDO(PST_PAD_CRC)) = (uint8_t)(pst_crc_test() == PST_OK);
    PST_REG8(PST_GPDO(PST_PAD_DMA)) = (uint8_t)(pst_dma_test() == PST_OK);

    pst_etimer_start();
    pst_stm_start();

    for (;;) {
        pst_stm_poll(&stm_level);
        fccu_level =
            (uint8_t)((PST_REG32(PST_FCCU_NCF_S0) >> PST_FCCU_NCF_HARNESS) &
                      1UL);
        PST_REG8(PST_GPDO(PST_PAD_FCCU)) = fccu_level;
    }
}
