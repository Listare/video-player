#include <lcms2.h>
#include <stdint.h>

// Build a red-fastest 33³ LUT once, outside the frame loop.
int vp_icc(const void *data, uint32_t length, uint32_t *lut) {
    cmsHPROFILE dst = cmsOpenProfileFromMem(data, length);
    if (!dst) return 0;
    cmsHPROFILE src = cmsCreate_sRGBProfile();
    cmsHTRANSFORM transform = src ? cmsCreateTransform(src, TYPE_RGB_16, dst,
        TYPE_RGB_16, INTENT_RELATIVE_COLORIMETRIC, cmsFLAGS_BLACKPOINTCOMPENSATION) : NULL;
    if (src) cmsCloseProfile(src);
    cmsCloseProfile(dst);
    if (!transform) return 0;
    for (int b=0; b<=32; b++) {
        for (int g=0; g<=32; g++) {
            uint16_t row[33][3];
            for (int r=0; r<=32; r++) {
                row[r][0] = r * 65535 / 32;
                row[r][1] = g * 65535 / 32;
                row[r][2] = b * 65535 / 32;
            }
            cmsDoTransform(transform,row,row,33);
            for (int r=0; r<=32; r++) {
                *lut++ = (row[r][0] >> 6) | ((row[r][1] >> 6) << 10) |
                    ((uint32_t)(row[r][2] >> 6) << 20) | (3u << 30);
            }
        }
    }
    cmsDeleteTransform(transform);
    return 1;
}
